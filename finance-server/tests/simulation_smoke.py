#!/usr/bin/env python3
"""Run the finance and payment flows against a disposable PostgreSQL database."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import random
import socket
import subprocess
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen
from uuid import uuid4


ROOT = Path(__file__).resolve().parents[1]
TODAY = datetime.now(timezone(timedelta(hours=8))).date()
YESTERDAY = (TODAY - timedelta(days=1)).isoformat()


def new_id():
    return str(uuid4())


def wait_for(probe, accepts):
    last = None
    for _ in range(160):
        try:
            last = probe()
            if accepts(last):
                return last
        except URLError:
            pass
        time.sleep(0.05)
    raise AssertionError(f"condition timed out: {last}")


class Simulation:
    def __init__(self, executable, psql, env, base_url):
        self.executable = executable
        self.psql = psql
        self.env = env
        self.base_url = base_url
        self.credentials = self.cli("seed-simulation")
        self.org = self.credentials["org_id"]
        self.merchant = new_id()
        self.customer = new_id()
        self.supplier = new_id()

    def cli(self, *args):
        return json.loads(subprocess.check_output([self.executable, *args], env=self.env))

    def request(self, path, body=None, *, actor="operator", expected=200, key=None, method=None, org=None):
        headers = {}
        if actor:
            headers["Authorization"] = f"Bearer {self.credentials['actors'][actor]['token']}"
            headers["X-Org-Id"] = org or self.org
        encoded = None
        if body is not None:
            headers.update({"Content-Type": "application/json", "Idempotency-Key": key or new_id()})
            encoded = json.dumps(body).encode()
        request = Request(self.base_url + path, data=encoded, headers=headers, method=method)
        try:
            with urlopen(request, timeout=3) as response:
                status, value = response.status, json.load(response)
        except HTTPError as response:
            status, value = response.code, json.load(response)
        allowed = expected if isinstance(expected, tuple) else (expected,)
        assert status in allowed, (request.method, path, status, allowed, value)
        return value

    def trade(self, kind, amounts, partner, originals=None, *, hold=None, posting=None, version=1, wait=True):
        posting = posting or new_id()
        event = {
            "event_id": new_id(), "type": "TradePosted.v1", "org_id": self.org,
            "aggregate_id": posting, "aggregate_version": version,
            "occurred_at": datetime.now(timezone.utc).isoformat(), "correlation_id": new_id(),
            "payload": {"posting_id": posting, "doc_id": new_id(), "trade_type": kind,
                        "partner_id": partner, "currency": "CNY", "due_on": YESTERDAY,
                        "hold_id": hold, "lines": [
                            {"line_id": new_id(), "order_line_id": new_id(), "amount_minor": str(amount),
                             "cost_minor": "0", "original_line_id": originals[index] if originals else None}
                            for index, amount in enumerate(amounts)
                        ]},
        }
        assert self.deliver(event) == self.deliver(event)
        if not wait:
            return event
        receipts = self.receipts(posting, version)
        assert receipts[-1]["type"] == "FinanceEntryPosted.v1", receipts
        return receipts[-1]["payload"]["entries"]

    def deliver(self, event, expected=202):
        return self.request("/simulation/trade-events", event, expected=expected)

    def receipts(self, posting, n):
        path = f"/simulation/trade-entries/{posting}"
        return wait_for(lambda: self.request(path)["items"], lambda items: len(items) == n)

    def open_item(self, item):
        return self.request(f"/open-items/{item}")

    def draft(self, kind, amount, partner, sources, **extra):
        return self.request("/fund-instructions", {
            "kind": kind, "amount_minor": str(amount), "currency": "CNY",
            "merchant_id": self.merchant, "partner_id": partner, "counterparty_ref": new_id(),
            "source_items": [{"item_id": item, "amount_minor": str(value)} for item, value in sources],
            **extra,
        }, expected=202)["instruction_id"]

    def execute(self, instruction, status="succeeded"):
        path = f"/fund-instructions/{instruction}"
        key = new_id()
        payload = {"expected_version": 1}
        assert self.request(path + "/approve", payload, expected=403)["code"] == "PERMISSION_DENIED"
        first = self.request(path + "/approve", payload, actor="reviewer", key=key, expected=202)
        assert self.request(path + "/approve", payload, actor="reviewer", key=key, expected=202) == first
        detail = wait_for(lambda: self.request(path + "?include_channel=true", actor="reviewer"),
                          lambda result: result["status"] in {"succeeded", "failed", "review"})
        assert detail["status"] == status, detail
        if status == "succeeded":
            assert detail["channel"]["simulated"] is True
            assert detail["channel"]["operation_id"] == instruction
            assert self.request(f"/settlements/{detail['settlement_id']}")["simulated"] is True
        return detail

    def fixture_sql(self, sql):
        result = subprocess.run([self.psql, "-X", "-d", self.env["FINANCE_DATABASE_URL"],
                                 "-v", "ON_ERROR_STOP=1", "-c", sql],
                                text=True, stdout=subprocess.PIPE)
        assert result.returncode == 0 and result.stdout.strip() == "UPDATE 1", result.stdout

    def elapse_cooling(self, payee):
        self.fixture_sql(f"""UPDATE payee_account SET cooling_until=clock_timestamp()-interval '1 second'
                             WHERE org_id='{self.org}'::uuid AND id='{payee}'::uuid AND status='verified'""")


def verify(s, rng):
    assert s.request("/me/access", actor=None, expected=401)["code"] == "UNAUTHENTICATED"
    assert s.request("/me/access")["org_id"] == s.org
    assert s.request("/me/organizations")["items"][0]["org_id"] == s.org
    operator = s.credentials["actors"]["operator"]["member_id"]
    assert s.request(f"/members/{operator}/status", {"expected_version": 1, "enabled": False, "reason": "last admin"},
                     method="PUT", expected=409)["code"] == "STATE_CONFLICT"

    amount = rng.randint(10_000, 50_000)
    refund = rng.randint(1000, amount // 2)
    collected, = s.trade("shipment", [amount], s.customer)
    item = collected["entry_id"]
    assert s.request(f"/open-items/{item}", org=new_id(), expected=403)["code"] == "PERMISSION_DENIED"
    instruction = s.draft("collection", amount, s.customer, [(item, amount)])
    collection = s.execute(instruction)
    assert collection["source_items"][0]["consumed_minor"] == str(amount)
    assert s.open_item(item)["unapplied_minor"] == "0"
    assert s.open_item(item)["held_minor"] == "0"
    assert collection["channel"]["refund_balance"]["paid_minor"] == str(amount)

    returned, = s.trade("sales_return", [refund], s.customer, [collected["line_id"]])
    refund_item = returned["entry_id"]
    refund_instruction = s.draft("refund", refund, s.customer, [(refund_item, refund)],
                                 original_payment_id=instruction, refund_reason="simulated customer return")
    result = s.execute(refund_instruction)
    assert result["channel"]["refund_balance"]["refundable_minor"] == str(amount - refund)
    assert s.open_item(refund_item)["unapplied_minor"] == "0"

    second_return, = s.trade("sales_return", [amount], s.customer, [collected["line_id"]])
    second_item = second_return["entry_id"]
    over_refund = s.draft("refund", amount, s.customer, [(second_item, amount)],
                          original_payment_id=instruction, refund_reason="exercise refund limit")
    result = s.execute(over_refund, "failed")
    assert result["failure_code"] == "REFUND_UNAVAILABLE"
    assert result["source_items"][0]["released_minor"] == str(amount)
    assert s.open_item(second_item)["held_minor"] == "0"
    retry_path = f"/fund-instructions/{over_refund}/retry"
    with ThreadPoolExecutor(max_workers=2) as pool:
        retries = list(pool.map(lambda _: s.request(retry_path, {}, expected=(202, 409)), range(2)))
    assert sorted(value.get("status", value.get("code", "")) for value in retries) == ["RETRY_ALREADY_ACTIVE", "draft"]

    remaining = amount - refund
    contest_amount = remaining // 2 + 1
    first_return, second_return = s.trade("sales_return", [contest_amount, contest_amount], s.customer,
                                          [collected["line_id"], collected["line_id"]])
    contestants = [s.draft("refund", contest_amount, s.customer, [(line["entry_id"], contest_amount)],
                           original_payment_id=instruction, refund_reason="concurrent return")
                   for line in (first_return, second_return)]
    with ThreadPoolExecutor(max_workers=2) as pool:
        list(pool.map(lambda candidate: s.request(f"/fund-instructions/{candidate}/approve", {"expected_version": 1},
                                                  actor="reviewer", expected=202), contestants))
    outcomes = [wait_for(lambda: s.request(f"/fund-instructions/{candidate}"),
                         lambda detail: detail["status"] in {"succeeded", "failed"}) for candidate in contestants]
    assert sorted(detail["status"] for detail in outcomes) == ["failed", "succeeded"]
    assert s.request(f"/fund-instructions/{instruction}?include_channel=true", actor="reviewer")[
        "channel"]["refund_balance"]["refundable_minor"] == str(remaining - contest_amount)

    payable_amount = rng.randint(2000, 20000)
    received, = s.trade("receipt", [payable_amount], s.supplier)
    payable = received["entry_id"]
    change = s.request("/payee-account-changes", {
        "change_kind": "create", "evidence_ref": "fixture:payee", "reason": "test account",
        "new_snapshot": {"partner_id": s.supplier, "kind": "bank", "account_name": "Sample supplier",
                         "account_no_token": new_id(), "bank_name": "Sample bank", "currency": "CNY"},
    }, expected=201)
    assert change["payee_id"] is None
    applied = s.request(f"/payee-account-changes/{change['change_id']}/approve", {}, actor="reviewer")
    payee_id = applied["payee_id"]
    verified = s.request(f"/payee-accounts/{payee_id}/verify", {
        "expected_version": applied["applied_version"], "evidence_ref": "fixture:account-proof",
    }, actor="reviewer")
    payout = {"kind": "payout", "amount_minor": str(payable_amount), "currency": "CNY",
              "partner_id": s.supplier, "counterparty_ref": "fixture:supplier", "merchant_id": s.merchant,
              "payee_account_id": payee_id, "payee_version": verified["version"],
              "source_items": [{"item_id": payable, "amount_minor": str(payable_amount)}]}
    assert s.request("/fund-instructions", payout, expected=409)["code"] == "PAYEE_NOT_READY"
    s.elapse_cooling(payee_id)
    payout_id = s.request("/fund-instructions", payout, expected=202)["instruction_id"]
    paid = s.execute(payout_id)
    assert paid["payee_snapshot"]["payee_version"] == verified["version"]
    assert "account_no_token" not in paid["payee_snapshot"]
    assert s.open_item(payable)["unapplied_minor"] == "0"

    bank = s.request("/bank-accounts", {"kind": "bank", "currency": "CNY", "account_name": "Fixture account",
                     "account_no_token": new_id(), "opened_on": "2000-01-01"}, expected=201)["bank_account_id"]
    bank_opening = s.request("/bank-opening-balances", {
        "bank_account_id": bank, "as_of": YESTERDAY, "currency": "CNY", "amount_minor": str(amount),
        "evidence_ref": "fixture:initial-bank-statement",
    }, expected=201)["opening_balance_id"]
    s.request(f"/bank-opening-balances/{bank_opening}/approve", {"expected_version": 1}, actor="reviewer")
    s.request(f"/bank-opening-balances/{bank_opening}/post", {"expected_version": 2}, actor="reviewer")
    reversed_opening = s.request(f"/bank-opening-balances/{bank_opening}/reverse",
                                 {"expected_version": 3, "reason": "fixture correction"}, actor="reviewer", expected=201)
    assert reversed_opening["status"] == "reversed" and reversed_opening["reversal_ref"]

    overdraft = s.request("/bank-opening-balances", {
        "bank_account_id": bank, "as_of": YESTERDAY, "currency": "CNY", "amount_minor": str(-amount),
        "evidence_ref": "fixture:overdraft",
    }, expected=201)["opening_balance_id"]
    s.request(f"/bank-opening-balances/{overdraft}/approve", {"expected_version": 1}, actor="reviewer")
    s.request(f"/bank-opening-balances/{overdraft}/post", {"expected_version": 2}, actor="reviewer")
    assert s.request(f"/bank-opening-balances/{overdraft}/reverse",
                     {"expected_version": 3, "reason": "fixture cancelled overdraft"}, actor="reviewer", expected=201)["reversal_ref"]

    opening = s.request("/opening-imports", {
        "book": "customer", "cutoff": YESTERDAY, "source_ref": "fixture:opening-receivables",
        "lines": [{"partner_id": s.customer, "side": "debit", "currency": "CNY",
                   "amount_minor": str(amount), "source_line_key": new_id(), "due_on": YESTERDAY}],
    }, expected=201)["import_id"]
    s.request(f"/opening-imports/{opening}/validate", {"expected_version": 1})
    s.request(f"/opening-imports/{opening}/approve", {"expected_version": 2}, actor="reviewer")
    s.request(f"/opening-imports/{opening}/post", {"expected_version": 3}, actor="reviewer")
    entry, = s.request(f"/open-items?posting_id={opening}")["items"]
    assert entry["unapplied_minor"] == str(amount)
    reverse_opening = s.request(f"/opening-imports/{opening}/reverse",
                                {"expected_version": 4,"reason": "fixture correction"}, actor="reviewer", expected=201)
    assert reverse_opening["reversal_ref"] and s.open_item(entry["item_id"])["unapplied_minor"] == "0"

    new_sale, = s.trade("shipment", [amount], s.customer)
    settlement = {"source": "bank", "bank_account_id": bank, "bank_reference": new_id(), "bank_business_date": YESTERDAY,
                  "partner_id": s.customer, "book": "customer", "direction": "in", "currency": "CNY",
                  "amount_minor": str(amount), "counterparty_name": "Fixture customer", "counterparty_last_four": "0420",
                  "evidence_ref": "fixture:bank-slip"}
    key = new_id()
    draft = s.request("/settlements", settlement, key=key, expected=201)
    assert s.request("/settlements", settlement, key=key, expected=201) == draft
    assert s.request("/settlements", dict(settlement, amount_minor="7"), key=key, expected=409)["code"] == "IDEMPOTENCY_CONFLICT"
    assert s.request("/settlements", dict(settlement, bank_business_date=TODAY.isoformat()), expected=409)["code"] == "BANK_FLOW_CONFLICT"
    funds = draft["settlement_id"]
    review = {"expected_version": 1, "decision": "approve"}
    assert s.request(f"/settlements/{funds}/review", review, expected=403)["code"] == "PERMISSION_DENIED"
    target = new_sale["entry_id"]
    allocation = {"expected_settlement_version": 1, "items": [{"item_id": target, "amount_minor": str(refund), "expected_version": 1}]}
    assert s.request(f"/settlements/{funds}/allocate", allocation, expected=409)["code"] == "SETTLEMENT_NOT_POSTED"
    s.request(f"/settlements/{funds}/review", review, actor="reviewer")
    observed = s.request("/settlements?" + urlencode({"bank_business_date": YESTERDAY}))["items"]
    assert any(row["settlement_id"] == funds and row["in_transit"] for row in observed)
    preview = s.request(f"/settlements/{funds}/allocation-preview", {"item_ids": [target]})
    expected_version = preview["expected_settlement_version"]
    assert expected_version == 2
    allocation["expected_settlement_version"] = expected_version
    with ThreadPoolExecutor(max_workers=2) as pool:
        allocated = list(pool.map(lambda _: s.request(f"/settlements/{funds}/allocate", allocation, expected=(201, 409)), range(2)))
    assert [value["code"] for value in allocated if "code" in value] == ["VERSION_CONFLICT"]
    link, = next(value["allocations"] for value in allocated if "allocations" in value)
    first_snapshot = s.cli("issue-snapshot", s.org)
    historical = "?as_of=" + first_snapshot["cutoff"].replace("+", "%2B")
    assert s.request(f"/open-items/{target}" + historical)["unapplied_minor"] == str(amount - refund)
    aging_filter = {"partner_id": s.customer, "book": "customer", "direction": "debit"}
    def aging(cutoff=None):
        params = dict(aging_filter)
        if cutoff:
            params["as_of"] = cutoff
        return s.request("/reports/aging?" + urlencode(params))
    fixed_aging = aging(first_snapshot["cutoff"])
    original_group, = [r for r in fixed_aging["items"] if r["due_on"] == YESTERDAY]
    assert fixed_aging["snapshot_id"] == first_snapshot["snapshot_id"] and original_group["overdue_days"] == 1
    assert original_group["due_status"] == "overdue" and fixed_aging["items"] == aging()["items"]
    s.request("/reports/aging?as_of=2000-01-01T00:00:00Z", expected=422)
    s.request("/reports/aging?book=supplier&direction=invalid", expected=400)
    reverse_body = {"expected_debit_version": link["debit"]["version"], "expected_credit_version": link["credit"]["version"],
                    "reason": "fixture reallocation"}
    s.request(f"/allocations/{link['allocation_id']}/reverse", reverse_body, expected=201)
    assert s.request(f"/allocations/{link['allocation_id']}/reverse", reverse_body, expected=409)["code"] == "ALLOCATION_ALREADY_REVERSED"
    assert s.open_item(target)["unapplied_minor"] == str(amount)
    old = s.request(f"/open-items/{target}" + historical)
    assert old["unapplied_minor"] == str(amount - refund)
    assert old["snapshot_id"] == first_snapshot["snapshot_id"]
    assert "held_minor" not in old and "version" not in old
    assert aging(first_snapshot["cutoff"])["items"] == fixed_aging["items"]
    current_group, = [r for r in aging()["items"] if r["due_on"] == YESTERDAY]
    assert int(current_group["unapplied_minor"]) - int(original_group["unapplied_minor"]) == refund
    assert int(original_group["applied_minor"]) - int(current_group["applied_minor"]) == refund
    reverse = s.request(f"/settlements/{funds}/reverse", {"expected_version": s.request(f"/settlements/{funds}")["version"],
                                                           "reason": "fixture correction"}, expected=201)["settlement_id"]
    s.request(f"/settlements/{reverse}/review", review, actor="reviewer")
    assert s.request(f"/settlements/{funds}")["status"] == "reversed"
    assert s.request(f"/settlements/{reverse}")["available_minor"] == "0"

    positive, gift = s.trade("shipment", [amount, 0], s.customer)
    originals = [positive["line_id"], gift["line_id"]]
    hold = s.request("/simulation/reversal-holds", {"request_id": new_id(), "original_line_ids": originals}, expected=201)
    entries = s.trade("reversal", [amount, 0], s.customer, originals, hold=hold["hold_id"])
    assert len(entries) == 2
    assert s.open_item(positive["entry_id"])["unapplied_minor"] == "0"
    assert s.request("/allocations?" + urlencode({"item_id": gift["entry_id"]}))["items"] == []

    fee_amount = rng.randint(1, 100)
    collection_settlement = collection["settlement_id"]
    fee = s.request("/fund-fees", {"settlement_id": collection_settlement, "fee_kind": "processing",
        "direction": "charge", "amount_minor": str(fee_amount), "statement_date": YESTERDAY, "currency": "CNY",
        "evidence_ref": "fixture:fee", "source_line_key": new_id()}, actor="reviewer", expected=201)["fee_id"]
    batch = new_id()
    lines = [{"merchant_ref": s.merchant, "batch_ref": batch, "source_line_key": new_id(), "settlement_id": collection_settlement,
              "currency": "CNY", "signed_minor": str(amount)},
             {"merchant_ref": s.merchant, "batch_ref": batch, "source_line_key": new_id(), "settlement_id": collection_settlement,
              "currency": "CNY", "signed_minor": str(-fee_amount), "fee_id": fee}]
    match = {"bank_account_id": bank, "bank_reference": new_id(), "bank_business_date": YESTERDAY, "currency": "CNY",
             "signed_minor": str(amount - fee_amount), "evidence_ref": "fixture:batch", "lines": lines}
    bad_key = new_id()
    mismatch = s.request("/reconciliation/bank-matches", dict(match, signed_minor="1"),
                         actor="reviewer", key=bad_key, expected=409)
    assert mismatch["code"] == "BANK_MATCH_NOT_BALANCED"
    replay = s.request("/reconciliation/bank-matches", dict(match, signed_minor="1"),
                       actor="reviewer", key=bad_key, expected=409)
    assert mismatch.pop("request_id") != replay.pop("request_id")
    assert replay == mismatch
    mismatch_id = mismatch["details"]["difference_id"]
    assert s.request(f"/reconciliation/differences/{mismatch_id}", actor="reviewer")["status"] == "open"
    matched = s.request("/reconciliation/bank-matches", match, actor="reviewer", expected=201)
    assert s.request("/reconciliation/bank-matches", dict(match, lines=lines[::-1]), actor="reviewer", expected=201) == matched
    assert len(s.request(f"/reconciliation/bank-matches/{matched['bank_flow_id']}", actor="reviewer")["lines"]) == 2
    assert s.request("/reconciliation/differences", actor="viewer", expected=403)["code"] == "PERMISSION_DENIED"
    diff = {"statement_date": YESTERDAY, "source": "bank", "reference": new_id(), "currency": "CNY",
            "reason_code": "UNSETTLED_IN_TRANSIT", "reason": "fixture timing"}
    diff_id = s.request("/reconciliation/differences", diff, actor="reviewer", expected=201)["difference_id"]
    assert s.request("/reconciliation/differences", diff, actor="reviewer", expected=201)["difference_id"] == diff_id
    resolution = {"resolution": "fixture matched", "evidence_ref": "fixture:bank-slip"}
    s.request(f"/reconciliation/differences/{diff_id}/resolve", resolution, actor="reviewer")
    assert s.request(f"/reconciliation/differences/{diff_id}/resolve", resolution, actor="reviewer", expected=409)["code"] == "DIFFERENCE_ALREADY_RESOLVED"

    posting = new_id()
    next_event = s.trade("shipment", [1], s.customer, posting=posting, version=2, wait=False)
    assert s.request(f"/simulation/trade-entries/{posting}")["items"] == []
    invalid = s.trade("shipment", [amount, -1], s.customer, posting=posting, version=1, wait=False)
    receipts = s.receipts(posting, 2)
    assert [row["type"] for row in receipts] == ["FinanceEntryRejected.v1", "FinanceEntryPosted.v1"]
    assert len(s.request(f"/open-items?posting_id={posting}")["items"]) == 1
    assert s.deliver(dict(invalid, correlation_id=new_id()), expected=409)["code"] == "EVENT_CONFLICT"
    assert s.deliver(next_event)["event_id"] == next_event["event_id"]
    s.fixture_sql(f"""UPDATE finance_inbox SET applied_at=now()-interval '91 days'
                      WHERE org_id='{s.org}'::uuid AND event_id='{next_event["event_id"]}'::uuid""")
    s.fixture_sql(f"""UPDATE finance_outbox SET delivered_at=now()-interval '91 days'
                      WHERE org_id='{s.org}'::uuid AND destination='psi' AND aggregate_id='{posting}'::uuid
                      AND aggregate_version=1""")
    assert s.cli("archive-events") == {"inbox": 1, "outbox": 1}
    assert s.deliver(next_event)["event_id"] == next_event["event_id"]
    assert s.deliver(dict(next_event, correlation_id=new_id()), expected=409)["code"] == "EVENT_CONFLICT"
    assert s.cli("check-balances", s.org)["mismatched_items"] == 0
    print(f"PASS collection={amount} payout={payable_amount} refund={refund} fee={fee_amount} (minor units)")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin", default=str(ROOT / "target/debug/finance-server"))
    parser.add_argument("--psql", default="psql")
    parser.add_argument("--seed", type=int)
    args = parser.parse_args()
    env = dict(os.environ, FINANCE_MODE="simulation", FINANCE_CURSOR_KEY=new_id(), RUST_LOG="warn")
    assert env.get("FINANCE_DATABASE_URL"), "set FINANCE_DATABASE_URL to a disposable PostgreSQL database"
    for name in ("FINANCE_ACCOUNT_URL", "FINANCE_PSI_URL", "FINANCE_GRPC_ADDR", "FINANCE_MCP_ADDR"):
        env.pop(name, None)
    subprocess.run([args.bin, "migrate"], env=env, check=True)
    with socket.socket() as port:
        port.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{port.getsockname()[1]}"
    env["FINANCE_HTTP_ADDR"] = address
    s = Simulation(args.bin, args.psql, env, f"http://{address}/api/v1")
    server = subprocess.Popen([args.bin, "serve"], env=env)
    try:
        base_url = s.base_url
        s.base_url = base_url.removesuffix("/api/v1")
        wait_for(lambda: s.request("/healthz", actor=None), lambda value: value["status"] == "ok")
        s.base_url = base_url
        verify(s, random.Random(args.seed))
    finally:
        server.terminate()
        server.wait(timeout=5)


if __name__ == "__main__":
    main()
