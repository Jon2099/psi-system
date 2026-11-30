# /// script
# requires-python = ">=3.12"
# dependencies = ["cryptography>=43", "grpcio-tools>=1.70", "psycopg[binary]>=3.2"]
# ///
"""Verify documented business answers using an isolated Agent, sources, and accounts."""

import argparse
from collections import Counter
from datetime import datetime, time as local_time, timedelta
from decimal import Decimal
from hashlib import sha256
import json
import os
from pathlib import Path
import sys
import time
from urllib.parse import parse_qs, urlsplit
import uuid
from zoneinfo import ZoneInfo

from cryptography.hazmat.primitives.asymmetric import ec
import psycopg

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "account-server" / "tests"))
import oidc_smoke as oidc
import dpop_smoke as dpop

INVENTORY_SCOPES = "openid offline_access psi.inventory.read account.self.read"
BUSINESS_SCOPES = INVENTORY_SCOPES + " psi.order.read finance.items.read finance.allocations.read"


class Agent:
    def __init__(self, organization, redirect, client_id="psi-web", scopes=BUSINESS_SCOPES):
        self.organization = organization
        self.client = oidc.opener()
        self.key = ec.generate_private_key(ec.SECP256R1())
        jkt = dpop.hash_text(dpop.encode(dpop.public(self.key)))
        oidc.REDIRECT = redirect
        request, _, login = oidc.auth(
            self.client, client_id, scopes,
            resource="agent-api", dpop_jkt=jkt, org_id=organization,
        )
        _, _, consent = oidc.login(self.client, login, oidc.ADMIN, oidc.ADMIN_PASSWORD)
        _, _, redirect_html = oidc.call(
            self.client, "/session/authorize", 200, "POST",
            {**oidc.Form(consent).values, "decision": "allow"}, form=True,
            extra_headers={"Sec-Fetch-Mode": "navigate"},
        )
        page = dpop.CallbackPage()
        page.feed(redirect_html)
        callback = urlsplit(page.link)
        params = parse_qs(callback.query)
        if (callback._replace(query="").geturl() != redirect
                or params.get("state") != [request["state"]] or params.get("iss") != [oidc.ISSUER]
                or len(params.get("code", [])) != 1):
            raise RuntimeError("Agent authorization returned an invalid callback")
        code = params["code"][0]
        form = {"grant_type": "authorization_code", "client_id": client_id, "code": code,
                "redirect_uri": redirect, "code_verifier": oidc.VERIFIER}
        _, headers, _ = dpop.token(form, dpop.proof(self.key), 400)
        _, _, token = dpop.token(form, dpop.proof(self.key, headers["DPoP-Nonce"]))
        self.token = token["access_token"]
        self.nonce = None

    def call(self, path, expected=200, method="GET", body=None, idem=None):
        path = "/agent/api/v1/" + path
        for _ in range(2):
            proof = dpop.proof(
                self.key, self.nonce, htm=method, htu=oidc.ISSUER + path.split("?")[0],
                ath=dpop.hash_text(self.token),
            )
            status, headers, response = oidc.call(
                self.client, path, (expected, 401), method, body, key=idem,
                extra_headers={"Authorization": "DPoP " + self.token, "DPoP": proof,
                               "X-Org-Id": self.organization},
            )
            if status == expected:
                return response
            self.nonce = headers.get("DPoP-Nonce")
            if not self.nonce:
                raise RuntimeError("Agent rejected the test grant")
        raise RuntimeError("Agent authentication nonce retry exhausted")

    def question(self, text, context=None, conversation=None):
        if conversation is None:
            conversation = self.call("conversations", 201, "POST")["conversation_id"]
        result = self.call(
            f"conversations/{conversation}/messages", 202, "POST",
            {"text": text, "context": context or {}}, str(uuid.uuid4()),
        )
        run_id = result["run_id"]
        deadline = time.monotonic() + 65
        while time.monotonic() < deadline:
            status = self.call(f"runs/{run_id}")
            if status["status"] not in ("queued", "running"):
                return conversation, status
            time.sleep(0.2)
        raise TimeoutError("Agent did not deliver a terminal result")


def audit_run(database, run_id):
    with database.cursor() as cursor:
        cursor.execute("SELECT plan,tool_attempts,model_route FROM agent_run WHERE id=%s", (run_id,))
        plan, attempts, route = cursor.fetchone()
        cursor.execute(
            "SELECT target,outcome,reserved_input_tokens,reserved_output_tokens,prompt_tokens,completion_tokens "
            "FROM agent_model_attempt WHERE run_id=%s ORDER BY started_at",
            (run_id,),
        )
        fields = ("target", "outcome", "reserved_input", "reserved_output", "prompt", "completion")
        receipts = [dict(zip(fields, row)) for row in cursor.fetchall()]
    route = route or {}
    destinations = route.get("destinations", {})
    for receipt in receipts:
        receipt["destination_fingerprint"] = destinations.get(receipt["target"])
    return (plan or {}).get("calls", []), attempts, receipts, route.get("revision")


def finance_continuation(agent, fixture):
    conversation = None
    previous_run = None
    with psycopg.connect(os.environ["PSI_GOLDEN_AGENT_DATABASE_URL"], autocommit=True) as database:
        for intent, topic, book, direction in (
            ("receivables", "应收款", "customer", "debit"),
            ("payables", "应付款", "supplier", "credit"),
        ):
            total_run = None
            previous_args = None
            for mode, question in (
                ("sum", f"截至 {fixture['finance_cutoff_date']} 的未核销{topic}总额是多少？"),
                ("detail", "给我一个列表"),
                ("filter", "只看未核销"),
            ):
                conversation, result = agent.question(question, conversation=conversation)
                run_id = result["run_id"]
                with database.cursor() as cursor:
                    cursor.execute("SELECT plan FROM agent_run WHERE id=%s", (run_id,))
                    plan, = cursor.fetchone()
                calls = (plan or {}).get("calls") or []
                args = calls[0]["args"] if len(calls) == 1 else {}
                answer = result.get("answer") or {}
                passed = (
                    result["status"] == "completed" and answer.get("coverage") == "complete"
                    and (plan or {}).get("intent") == intent and len(calls) == 1
                    and calls[0]["tool"] == "finance_open_items"
                    and args.get("book") == book and args.get("direction") == direction
                    and args.get("outstanding") is True and bool(args.get("as_of"))
                )
                if mode == "sum":
                    total_run = run_id
                    passed = (passed and args.get("aggregate", {}).get("operation") == "sum"
                              and (plan or {}).get("task_id") == total_run
                              and not (plan or {}).get("based_on_run_id"))
                else:
                    passed = (passed and "aggregate" not in args and args.get("limit", 0) > 0
                              and args.get("as_of") == previous_args.get("as_of")
                              and (plan or {}).get("task_id") == total_run
                              and (plan or {}).get("based_on_run_id") == previous_run)
                print(json.dumps({"case": f"{intent}-{mode}", "passed": passed,
                                  "status": result["status"], "error": result.get("error_code"),
                                  "run": sha256(run_id.encode()).hexdigest()[:16]}, ensure_ascii=False))
                if not passed:
                    return 1
                previous_run, previous_args = run_id, args
    return 0


def model_route_matches(receipts, revision, expected_target, expected_revision):
    if expected_revision is not None and revision != expected_revision:
        return False
    completed = [receipt for receipt in receipts if receipt["outcome"] == "completed"]
    if expected_target is None:
        return bool(completed)
    return (len(completed) == 1 and completed[0]["target"] == expected_target
            and bool(completed[0]["destination_fingerprint"]))


def utc(text):
    return datetime.fromisoformat(text.replace("Z", "+00:00"))


def warehouse_facts(answer, expected):
    amounts = Counter(
        (fact["label"].rsplit(" · ", 1)[-1], fact.get("unit"), Decimal(fact["value"]))
        for fact in answer.get("facts", [])
        if fact.get("unit") is not None
    )
    return amounts == Counter((label, unit, amount) for (label, unit), amount in expected.items())


def inventory_scope(answer, calls, scope, start, end, timezone):
    evidence = answer.get("evidence", [])
    if len(calls) != 1 or calls[0]["tool"] != "inventory_period_summary" or len(evidence) != 1:
        return False
    item = evidence[0]
    window = item.get("window")
    args = calls[0]["args"]
    return (
        item["source"] == "psi-server" and window is not None
        and all(fact["evidence_id"] == item["evidence_id"] for fact in answer["facts"])
        and set(item["warehouse_ids"]) == set(scope["warehouse_ids"])
        and set(args.get("warehouse_ids", [])) == set(scope["warehouse_ids"])
        and set(args.get("sku_ids", [])) == set(scope["sku_ids"])
        and args["timezone"] == window["timezone"] == timezone
        and utc(args["start"]) == utc(window["start_inclusive"]) == start
        and utc(args["end"]) == utc(window["end_exclusive"]) == end
    )


def return_offset_checks(agent, run_id, answer, calls, fixture):
    purchase_id = fixture["offset_order_id"]
    expected_facts = {
        "采购款结论": ("已通过退货抵扣结清", None), "本单应付原额": ("72.00", "元"),
        "本单已核销实付": ("0.00", "元"), "本单退货抵扣": ("72.00", "元"), "本单未核销应付": ("0.00", "元"),
    }
    money = [fact for fact in answer.get("facts", []) if fact["label"] in expected_facts]
    evidence = answer.get("evidence", [])
    order = [item for item in evidence if item["tool"] == "order_fulfillment" and item["source"] == "psi-server"]
    finance = [item for item in evidence if item["source"] == "finance-server"
               and item["tool"] in {"finance_open_items", "finance_allocation_trace"}]
    expected_target = {"id": purchase_id, "org_id": fixture["org_id"],
                       "kind": "purchase_order", "service": "psi-server"}
    required_ids = {item["evidence_id"] for item in order + finance}
    checks = {
        "complete": answer.get("coverage") == "complete" and not answer.get("missing"),
        "money": len(money) == len(expected_facts)
        and {fact["label"]: (fact["value"], fact.get("unit")) for fact in money} == expected_facts,
        "order_scope": calls == [{"tool": "order_fulfillment",
                                  "args": {"order_kind": "purchase", "order_id": purchase_id}}]
        and len(order) == 1 and "record" in order[0].get("views", []),
        "evidence_dependencies": len(order) == 1 and len(finance) >= 3 and len(evidence) == len(required_ids)
        and all(fact["evidence_id"] == order[0]["evidence_id"] and set(fact.get("dependencies", [])) == required_ids
                for fact in money),
        "source_record": False,
        "allocation_chain": False,
    }
    if not all(checks[field] for field in ("complete", "money", "order_scope", "evidence_dependencies")):
        return checks
    order_evidence_id = order[0]["evidence_id"]
    record = agent.call(f"runs/{run_id}/evidence/{order_evidence_id}?view=record")
    checks["source_record"] = (record.get("source"), record.get("evidence_id"), record.get("target")) == (
        "psi-server", order_evidence_id, expected_target,
    )
    open_items = []
    allocations = []
    for item in finance:
        evidence_id = item["evidence_id"]
        page = agent.call(f"runs/{run_id}/evidence/{evidence_id}?view=detail")
        if (page.get("source"), page.get("evidence_id"), page.get("coverage")) != (
            "finance-server", evidence_id, "complete",
        ):
            return checks
        entries = open_items if item["tool"] == "finance_open_items" else allocations
        entries.extend(page["items"])
    checks["allocation_chain"] = return_offset_chain(open_items, allocations)
    return checks


def return_offset_chain(open_items, allocations):
    receipts = {}
    returns = {}
    for row in open_items:
        if row.get("currency") != "CNY":
            return False
        item_id = row.get("item_id")
        if not item_id or item_id in receipts or item_id in returns:
            return False
        match (row.get("entry_type"), row.get("direction")):
            case ("receipt", "credit"):
                receipts[item_id] = row
            case ("purchase_return", "debit"):
                returns[item_id] = row
            case _:
                return False
    if not receipts or not returns:
        return False
    for credit in returns.values():
        original = receipts.get(credit.get("original_item_id"))
        if (original is None or not original.get("order_line_id") or original.get("order_line_id") != credit.get("order_line_id")
                or not original.get("posting_id") or not credit.get("posting_id") or original["posting_id"] == credit["posting_id"]
                or not original.get("line_id") or not credit.get("line_id") or original["line_id"] == credit["line_id"]):
            return False
    active = {}
    reversals = []
    seen = set()
    for row in allocations:
        identity = row.get("allocation_id")
        if not identity or identity in seen or row.get("currency") != "CNY":
            return False
        seen.add(identity)
        if row.get("direction") == "forward":
            active[identity] = row
        elif row.get("direction") == "reverse":
            reversals.append(row)
        else:
            return False
    for row in reversals:
        original = active.pop(row.get("reverses_allocation_id"), None)
        if original is None or any(original[field] != row[field] for field in ("amount_minor", "debit", "credit")):
            return False
    applied = Counter()
    for row in active.values():
        credit, debit = row["credit"], row["debit"]
        amount = int(row["amount_minor"])
        purchase_return = returns.get(debit["id"])
        if (amount <= 0 or credit["kind"] != "open_item" or debit["kind"] != "open_item"
                or purchase_return is None or purchase_return["original_item_id"] != credit["id"]):
            return False
        applied[credit["id"]] += amount
        applied[debit["id"]] += amount
    return (
        sum(applied[item] for item in receipts) == 7200
        and all(applied[item] == int(row["original_minor"]) == int(row["applied_minor"])
                and int(row["unapplied_minor"]) == 0 for item, row in receipts.items())
        and all(applied[item] == int(row["applied_minor"]) for item, row in returns.items())
    )


def finance_outage(agent, fixture, scoped):
    question = "这笔采购款付清了吗？"
    context = {"reference": {"kind": "purchase_order", "id": fixture["offset_order_id"]}}

    def read(result, coverage):
        answer = result.get("answer") or {}
        if result["status"] != "completed" or answer.get("coverage") != coverage:
            raise SystemExit(f"Expected completed {coverage} answer, got {result['status']} / {answer.get('coverage')}")
        return answer

    def fact_key(fact):
        return fact["label"], fact["value"], fact.get("unit")

    def facts(answer):
        return Counter(map(fact_key, answer["facts"]))

    conversation, result = agent.question(question, context)
    baseline = read(result, "complete")
    if ("采购款结论", "已通过退货抵扣结清", None) not in facts(baseline):
        raise SystemExit("Fixture did not provide the expected return-offset purchase conclusion")
    baseline_id = result["run_id"]
    psi_ids = {e["evidence_id"] for e in baseline["evidence"] if e["source"] == "psi-server"}
    fulfillment = Counter(
        fact_key(f) for f in baseline["facts"]
        if f["evidence_id"] in psi_ids and not f.get("dependencies")
    )
    if not fulfillment:
        raise SystemExit("Fixture did not provide independent PSI fulfillment facts")

    print("Stop only the fixture finance service, then press Enter.", file=sys.stderr, flush=True)
    input()
    previous = read(agent.call(f"runs/{baseline_id}"), "partial")
    _, result = agent.question(question, context, conversation)
    current = read(result, "partial")
    outage_id = result["run_id"]
    for answer in (previous, current):
        if (facts(answer) != fulfillment or {e["source"] for e in answer["evidence"]} != {"psi-server"}
                or not any(gap.startswith("财务 · 来源暂不可用") for gap in answer["missing"])
                or "采购款结论：" in answer["text"]):
            raise SystemExit("Purchasing answer displayed unexpected facts or failed to explain the finance outage")
    _, result = agent.question(fixture["inventory_period_question"], scoped)
    inventory = read(result, "complete")
    quantities = {Decimal(f["value"]) for f in inventory["facts"]
                  if f["label"].endswith("期末库存") and f.get("unit") == "件"}
    if ({e["source"] for e in inventory["evidence"]} != {"psi-server"}
            or quantities != {Decimal(14)}):
        raise SystemExit("Independent inventory did not return the expected quantity")

    print("Restart the fixture finance service, then press Enter.", file=sys.stderr, flush=True)
    input()
    restored = read(agent.call(f"runs/{baseline_id}"), "complete")
    _, result = agent.question(question, context, conversation)
    fresh = read(result, "complete")
    preserved = read(agent.call(f"runs/{outage_id}"), "partial")
    if facts(restored) != facts(baseline) or facts(fresh) != facts(baseline) or facts(preserved) != fulfillment:
        raise SystemExit("Finance recovery produced inconsistent current or historical answers")
    print(json.dumps({"case": "finance-outage", "passed": True}, ensure_ascii=False))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("--model-version", help="Label the deployed model version and exercise model-routed variants.")
    parser.add_argument("--expected-model-target", help="Require model-routed variants to succeed on this registered alias.")
    parser.add_argument("--expected-route-revision", type=int, help="Require the saved route revision for model-routed variants.")
    parser.add_argument("--repeat", type=int, choices=range(1, 4), default=1)
    parser.add_argument("--cost-hidden", action="store_true")
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--inventory-only", action="store_true",
                       help="Run the inventory and loss cases without the return-offset fixture.")
    scope.add_argument("--finance-outage", action="store_true",
                       help="Check finance source isolation while the operator stops and restarts fixture finance.")
    scope.add_argument("--finance-continuation", action="store_true",
                       help="Check aggregate, detail and filter turns for both finance books in one conversation.")
    args = parser.parse_args()
    if (args.expected_model_target is not None or args.expected_route_revision is not None) and (
        not args.model_version or args.finance_outage or args.finance_continuation
    ):
        parser.error("Model assertions require --model-version and the golden business cases.")
    fixture = json.loads(args.fixture.read_text())
    agent = Agent(
        fixture["org_id"], fixture.get("redirect_uri", oidc.ISSUER + "/auth/callback"),
        fixture.get("client_id", "psi-web"),
        ("openid finance.items.read" if args.finance_continuation
         else INVENTORY_SCOPES if args.inventory_only else BUSINESS_SCOPES),
    )
    if args.finance_continuation:
        return finance_continuation(agent, fixture)
    scoped = {"sku_ids": [fixture["sku_id"]], "warehouse_ids": [fixture["warehouse_id"]]}
    if args.finance_outage:
        finance_outage(agent, fixture, scoped)
        return 0
    timezone = ZoneInfo(fixture.get("timezone", "Asia/Shanghai"))
    bounds = [utc(fixture[name]) for name in ("period_start", "period_end")]
    if any(bound.utcoffset() is None for bound in bounds):
        parser.error("Both inventory boundaries require an explicit timezone offset.")
    start, end = (bound.astimezone(timezone) for bound in bounds)
    if start.time() != local_time() or end.time() != local_time() or end.date() - start.date() != timedelta(days=7):
        parser.error("The inventory fixture must cover seven local days between midnight boundaries.")
    period = f"{start:%Y-%m-%d}至{end.date() - timedelta(days=1):%Y-%m-%d}（{timezone.key}）"
    stock_question = f"查询{period}库存和损耗"
    expected = {("期末库存", "件"): Decimal(14), ("期间净报损", "件"): Decimal(2)}
    if not args.cost_hidden:
        expected |= {("期末库存成本", "元"): Decimal(168), ("期间净报损成本", "元"): Decimal(24)}
    rows = []

    with psycopg.connect(os.environ["PSI_GOLDEN_AGENT_DATABASE_URL"], autocommit=True) as database:

        def capture_result(name, result, needs_model=False):
            calls, attempts, receipts, revision = audit_run(database, result["run_id"])
            model_route = model_route_matches(
                receipts, revision, args.expected_model_target, args.expected_route_revision,
            ) if needs_model else not receipts
            row = {
                "case": name, "status": result["status"], "error": result.get("error_code"),
                "run": sha256(result["run_id"].encode()).hexdigest()[:16],
                "tools": [call["tool"] for call in calls], "tool_attempts": attempts, "model": receipts,
                "model_revision": revision, "model_route": model_route,
            }
            rows.append(row)
            return result.get("answer") or {}, calls, row

        def capture(name, text, context=None, conversation=None, needs_model=False):
            conversation, result = agent.question(text, context, conversation)
            return (conversation, *capture_result(name, result, needs_model))

        def inventory(name, text, context, needs_model=False, conversation=None):
            conversation, answer, calls, row = capture(name, text, context, conversation, needs_model)
            row["facts"] = warehouse_facts(answer, expected)
            row["scope_and_window"] = inventory_scope(answer, calls, scoped, start, end, timezone.key)
            row["covered"] = row["status"] == "completed" and (
                answer.get("coverage") == ("partial" if args.cost_hidden else "complete")
            )
            row["passed"] = all(row[key] for key in ("model_route", "facts", "scope_and_window", "covered"))
            return conversation

        initial = inventory("explicit", stock_question, scoped)
        _, answer, calls, row = capture("previous-week", "再往前一周", conversation=initial)
        earlier = {("期末库存", "件"): Decimal(10), ("期间净报损", "件"): Decimal(0)}
        if not args.cost_hidden:
            earlier |= {("期末库存成本", "元"): Decimal(100), ("期间净报损成本", "元"): Decimal(0)}
        row["passed"] = (
            row["model_route"] and row["status"] == "completed" and warehouse_facts(answer, earlier)
            and inventory_scope(answer, calls, scoped, start - timedelta(days=7), start, timezone.key)
        )
        previous_start = start - timedelta(days=7)
        previous_period = f"{previous_start:%Y-%m-%d}至{start - timedelta(days=1):%Y-%m-%d}（{timezone.key}）"
        _, answer, calls, row = capture("empty-loss-ranking", f"查询{previous_period}的批次净报损数量排行", scoped)
        evidence = answer.get("evidence", [])
        facts = answer.get("facts", [])
        row["passed"] = (
            row["model_route"] and row["status"] == "completed" and row["tool_attempts"] == 2
            and answer.get("coverage") == "complete" and not answer.get("missing")
            and len(calls) == 1 and calls[0]["tool"] == "inventory_period_summary"
            and all(calls[0]["args"].get(key) == value for key, value in scoped.items())
            and utc(calls[0]["args"]["start"]) == previous_start and utc(calls[0]["args"]["end"]) == start
            and len(evidence) == len(facts) == 1 and evidence[0]["tool"] == "inventory_loss_ranking"
            and evidence[0]["warehouse_ids"] == scoped["warehouse_ids"]
            and utc(evidence[0]["window"]["start_inclusive"]) == previous_start
            and utc(evidence[0]["window"]["end_exclusive"]) == start
            and facts[0]["label"] == "可排序的报损批次（按数量）" and facts[0]["value"] == "0"
            and facts[0]["unit"] == "批" and not facts[0]["cost"] and facts[0]["evidence_id"] == evidence[0]["evidence_id"]
        )
        mixed_scope = {**scoped, "sku_ids": [fixture["sku_id"], fixture["weighed_sku_id"]]}
        _, answer, calls, row = capture("mixed-units", stock_question, mixed_scope)
        units = Counter(
            (fact.get("unit"), Decimal(fact["value"]))
            for fact in answer.get("facts", [])
            if fact["label"].endswith(" · 期末库存")
        )
        row["passed"] = (
            row["model_route"] and row["status"] == "completed"
            and units == Counter([("kg", Decimal("1.75")), ("件", Decimal(14))])
            and inventory_scope(answer, calls, mixed_scope, start, end, timezone.key)
        )
        conversation, answer, _, row = capture(
            "same-warehouse-name", f"查询{period}仓库“中心仓”的库存和损耗", {"sku_ids": [fixture["sku_id"]]},
        )
        choices = {choice["context"]["warehouse_ids"][0]: choice for choice in answer.get("candidates", [])}
        found = set(choices)
        row["passed"] = row["model_route"] and row["status"] == "clarification" and found == {
            fixture["warehouse_id"], fixture["other_warehouse_id"]
        }
        if row["passed"]:
            selected = choices[fixture["warehouse_id"]]
            inventory("selected-warehouse", selected["text"], selected["context"], conversation=conversation)

        if "hidden_warehouse_id" in fixture:
            _, answer, _, row = capture(
                "ungranted-warehouse", stock_question,
                {**scoped, "warehouse_ids": [fixture["hidden_warehouse_id"]]},
            )
            row["passed"] = (
                row["model_route"] and row["status"] == "clarification" and row["tool_attempts"] == 1
                and answer.get("coverage") == "clarification" and answer.get("choose_warehouse") is True
                and not answer.get("facts") and not answer.get("evidence")
            )
        if not args.inventory_only:
            _, result = agent.question(
                "这笔采购款付清了吗",
                {"reference": {"kind": "purchase_order", "id": fixture["offset_order_id"]}},
            )
            answer, calls, row = capture_result("return-offset", result)
            row.update(return_offset_checks(agent, result["run_id"], answer, calls, fixture))
            row["passed"] = row["model_route"] and row["status"] == "completed" and all(row[key] for key in (
                "complete", "money", "order_scope", "evidence_dependencies", "source_record", "allocation_chain",
            ))

        if args.model_version:
            for index in range(args.repeat):
                inventory(f"model-inventory-{index + 1}", f"把{period}的余量和破损数字都翻出来", scoped, True)
                inventory(f"model-leading-period-{index + 1}", f"{period}货还剩多少？破损了多少件？", scoped, True)

    totals = Counter("passed" if row["passed"] else "failed" for row in rows)
    report = {
        "suite": "inventory" if args.inventory_only else "business",
        "model_version": args.model_version, "expected_model_target": args.expected_model_target,
        "expected_route_revision": args.expected_route_revision, "totals": dict(totals), "cases": rows,
    }
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return bool(totals["failed"])


if __name__ == "__main__":
    sys.exit(main())
