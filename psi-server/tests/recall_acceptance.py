"""Exercise FEFO allocation, lot recall and customer trace using an unused expiry-controlled SKU."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
from decimal import Decimal
import json
import os
import uuid
from zoneinfo import ZoneInfo

from order_acceptance import place_order, rows
from shipment_roundtrip import Client


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("psi", "org", "supplier", "customer", "warehouse", "sku", "unit"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    buyer, sales, warehouse, inspector, supervisor = (
        Client(args.psi, args.org, os.environ[f"PSI_TEST_{role}_TOKEN"])
        for role in ("PURCHASER", "SALES", "WAREHOUSE", "QUALITY", "QUALITY_SUPERVISOR"))
    stock = {"warehouse_id": args.warehouse, "sku_id": args.sku}
    stock_unit = dict(stock, unit_code=args.unit)
    zone = ZoneInfo(warehouse.request("warehouses/" + args.warehouse)["timezone"])
    day = datetime.now(zone).date()
    today = day.isoformat()
    assert not rows(warehouse, "inventory/balances", **stock), "use an unused expiry-controlled SKU"

    def receive(label, quantity, shelf_days):
        order = place_order(buyer, "purchase-orders", args.supplier, today, stock_unit, quantity, "10")
        line = dict(stock, base_qty=quantity, internal_no=label + "-" + uuid.uuid4().hex,
                    purchase_line_id=order["lines"][0]["line_id"])
        draft = warehouse.request("receipts", {"business_date": today, "lines": [line]}, status=201)
        path = "receipts/" + draft["id"]
        warehouse.request(path + "/post", {"expected_version": draft["version"]})
        received, = warehouse.request(path)["lines"]
        lot = received["lot_id"]
        inspector.request(f"lots/{lot}/verify-dates", {
            "expected_version": received["lot_version"], "warehouse_id": args.warehouse,
            "date_rule_version": received["date_rule_version"], "produced_on": (day - timedelta(days=5)).isoformat(),
            "expires_on": (day + timedelta(days=shelf_days)).isoformat(), "date_source": "supplier_label",
            "evidence_ref": "fixture:label-" + label,
        })
        qc = inspector.request("inspections", {"source_stock_line_id": received["line_id"], "result": "验收合格",
            "inspected_at": datetime.now(timezone.utc).isoformat(), "qualified_qty": quantity,
            "quarantined_qty": "0", "evidence_ref": "fixture:inspection-" + label}, status=201)
        path = "inspections/" + qc["id"]
        approved = supervisor.request(path + "/approve", {"expected_version": qc["version"]})
        inspector.request(path + "/post", {"expected_version": approved["version"]})
        return lot

    def allocate(quantity, minimum):
        order = place_order(sales, "sales-orders", args.customer, today,
                            dict(stock_unit, min_remaining_days=minimum), quantity, "20")
        path = "sales-orders/" + order["id"]
        allocation = sales.request(path + "/reserve", {"expected_version": order["version"],
            "sales_line_id": order["lines"][0]["line_id"], "quantity": quantity})
        return path, allocation["allocations"]

    def make_shipment(picks):
        lines = [dict(stock, reservation_id=p["reservation_id"], lot_id=p["lot_id"], base_qty=format(Decimal(p["quantity"]).normalize(), "f")) for p in picks]
        doc = warehouse.request("shipments", {"business_date": today, "lines": lines}, status=201)
        actual = [{"reservation_id": p["reservation_id"], "actual_qty": format(Decimal(p["quantity"]).normalize(), "f"), "lot_id": p["lot_id"]} for p in picks]
        return "shipments/" + doc["id"], {"expected_version": doc["version"], "lines": actual}

    def recall(lots):
        draft = supervisor.request("recalls", {"lot_ids": lots, "reason": "供应商通知召回"}, status=201)
        path = "recalls/" + draft["id"]
        view = supervisor.request(path)
        assert view["status"] == "draft" and view["allowed_actions"] == ["recall.activate"]
        body = {"expected_version": draft["version"]}
        key = str(uuid.uuid4())
        with ThreadPoolExecutor(2) as pool:
            jobs = [pool.submit(supervisor.request, path + "/activate", body, key=key) for _ in range(2)]
            a, b = [job.result() for job in jobs]
        assert a == b and a["status"] == "active" and a["version"] == 2
        assert all(draft["id"] in [r["id"] for r in rows(supervisor, "recalls", status="active", lot_id=lot)]
                   for lot in lots)
        return draft["id"]

    early, late = receive("A", "5", 2), receive("B", "10", 10)
    strict, picks = allocate("8", 3)
    only, = picks
    assert only["lot_id"] == late and Decimal(only["quantity"]) == 8
    sales.request(strict + "/cancel", {"reason": "单独核对两种交付门槛", "expected_version": sales.request(strict)["version"]})
    path, split = allocate("8", 2)
    assert [(p["lot_id"], Decimal(p["quantity"])) for p in split] == [(early, 5), (late, 3)]
    shipment_path, actual = make_shipment(split)
    first_case = recall([early])
    conflict = warehouse.request(shipment_path + "/post", actual, status=409)
    assert conflict["code"] == "LOT_RECALLED"
    assert warehouse.request(shipment_path)["status"] == "draft"
    assert all(not any(e["kind"] == "shipment" for e in rows(warehouse, f"lots/{lot}/trace")) for lot in [early, late])
    order = sales.request(path)
    holds = order["lines"][0]["reservations"]
    assert {p["lot_id"]: p["state"] for p in holds} == {early: "pending_realloc", late: "active"}
    for hold in holds:
        sales.request("reservations/" + hold["reservation_id"] + "/release", {
            "expected_version": hold["version"], "expected_order_version": sales.request(path)["version"],
            "quantity": format(Decimal(hold["remaining"]).normalize(), "f"), "reason": "召回后重新分配整行",
        })
    order = sales.request(path)
    replacement, = sales.request(path + "/reserve", {"expected_version": order["version"],
        "sales_line_id": order["lines"][0]["line_id"], "quantity": "8"})["allocations"]
    assert replacement["lot_id"] == late and Decimal(replacement["quantity"]) == 8

    # A fresh batch has the same shelf life as A. Ship two before the supplier recalls it.
    sent_lot = receive("C", "5", 2)
    _, picks = allocate("2", 2)
    pick, = picks
    assert pick["lot_id"] == sent_lot
    shipment_path, actual = make_shipment(picks)
    warehouse.request(shipment_path + "/post", actual)
    sent, = warehouse.request(shipment_path)["lines"]
    second_case = recall([sent_lot])
    trace = rows(warehouse, f"lots/{sent_lot}/trace", limit=1)
    shipment, = [r for r in trace if r["kind"] == "shipment"]
    assert shipment["id"] == sent["line_id"] and shipment["customer_id"] == args.customer
    assert tuple(Decimal(shipment[k]) for k in ("shipped_qty", "outstanding_qty")) == (2, 2)
    assert sum(Decimal(r["on_hand"]) for r in trace if r["kind"] == "balance") == 3
    assert any(r["kind"] == "recall" and r["id"] == second_case for r in trace)
    def request_review(case_id, kind, lot=None, status=201):
        path = f"recalls/{case_id}"
        body = {"kind": kind, "lot_id": lot, "expected_version": inspector.request(path)["version"],
                "reason": "已核对召回货物流向", "evidence_ref": "fixture:review-file"}
        return inspector.request(path + "/reviews", body, status=status)

    def notify(case_id, reason=None):
        path = f"recalls/{case_id}"
        body = {"notified_at": datetime.now(timezone.utc).isoformat(), "evidence_ref": "fixture:customer-call",
                "outstanding_reason": reason, "expected_version": inspector.request(path)["version"]}
        return inspector.request(path + "/notifications/" + sent["line_id"], body, method="PUT")

    def decide(request, decision="approve", actor=supervisor, status=200):
        path = f"recalls/{request['id']}/reviews/{request['review_id']}"
        current = actor.request(path)
        body = {"decision": decision, "expected_version": current["case_version"], "reason": "已核查原始凭证"}
        reply = actor.request(path + "/decision", body, status=status)
        return reply

    assert request_review(second_case, "close", status=409)["code"] == "RECALL_INCOMPLETE"
    notify(second_case)
    assert request_review(second_case, "close", status=409)["code"] == "RECALL_INCOMPLETE"
    notice = notify(second_case, "客户尚待退回两公斤")
    assert Decimal(notice["reviewed_outstanding"]) == 2
    original_review = request_review(second_case, "close")
    detail = supervisor.request(f"recalls/{second_case}/reviews/{original_review['review_id']}")
    assert Decimal(detail["snapshot"]["shipments"][0]["outstanding_qty"]) == 2
    decide(original_review, actor=inspector, status=403)
    related = recall([early, sent_lot])
    returned = warehouse.request("sales-returns", {"business_date": today, "lines": [
        dict(stock, original_line_id=sent["line_id"], lot_id=sent_lot, base_qty="1")]}, status=201)
    return_path = "sales-returns/" + returned["id"]
    warehouse.request(return_path + "/post", {"expected_version": returned["version"]})
    return_line, = warehouse.request(return_path)["lines"]
    assert return_line["quality"] == "quarantined"
    common = {"shipment_line_id": sent["line_id"], "customer_id": args.customer, "lot_id": sent_lot, "quantity": "1"}
    path = f"recalls/{second_case}/dispositions"
    registered = []
    for details in ({"kind": "returned", "return_line_id": return_line["line_id"]}, {"kind": "destroyed"}):
        evidence = dict(common, **details, evidence_ref="fixture:recall-" + details["kind"], evidence_line_key=uuid.uuid4().hex)
        recorded = supervisor.request(path, evidence, status=201)
        assert supervisor.request(f"recalls/{related}/dispositions", evidence, status=201) == recorded
        supervisor.request(path, dict(evidence, quantity="2"), status=409)
        registered.append(recorded["id"])
    supervisor.request(path, dict(evidence, evidence_line_key=uuid.uuid4().hex), status=409)
    trace = rows(supervisor, f"lots/{sent_lot}/trace", limit=2)
    shipment, = [r for r in trace if r["kind"] == "shipment"]
    assert tuple(Decimal(shipment[k]) for k in ("returned_qty", "destroyed_qty", "outstanding_qty")) == (1, 1, 0)
    assert {r["id"] for r in trace if r["kind"] == "disposition"} == set(registered)
    assert {r["case_id"] for r in trace if r["kind"] == "notice"} == {second_case, related}
    for case in (second_case, related):
        case_path = f"recalls/{case}"
        who, = rows(supervisor, case_path + "/shipments", limit=1)
        assert who == supervisor.request(case_path)["shipments"]["items"][0]
        assert who["id"] == sent["line_id"] and who["outstanding_qty"] == shipment["outstanding_qty"]
    assert decide(original_review, status=409)["code"] == "RECALL_EVIDENCE_CHANGED"
    decide(original_review, decision="reject")
    close_request = request_review(second_case, "close")
    decide(close_request)
    assert inspector.request("recalls/" + second_case)["status"] == "closed"
    lot_path = f"lots/{sent_lot}/trace"
    assert warehouse.request(lot_path)["lot"]["recall_status"] == "blocked"
    decide(request_review(second_case, "release", sent_lot))
    assert warehouse.request(lot_path)["lot"]["recall_status"] == "blocked"
    notify(related)
    decide(request_review(related, "close"))
    withdraw = request_review(related, "release", sent_lot)
    decide(withdraw, decision="withdraw", actor=inspector)
    final_review = request_review(related, "release", sent_lot)
    key = str(uuid.uuid4())
    decision_path = f"recalls/{related}/reviews/{final_review['review_id']}/decision"
    body = {"expected_version": final_review["version"], "decision": "approve"}
    with ThreadPoolExecutor(2) as pool:
        jobs = [pool.submit(supervisor.request, decision_path, body, key=key) for _ in range(2)]
        assert jobs[0].result() == jobs[1].result()
    assert warehouse.request(lot_path)["lot"]["recall_status"] == "clear"
    assert warehouse.request(f"lots/{early}/trace")["lot"]["recall_status"] == "blocked"
    _, picks = allocate("1", 2)
    assert picks[0]["lot_id"] == sent_lot
    subsequent, actual = make_shipment(picks)
    warehouse.request(subsequent + "/post", actual)
    for case_id in [second_case, related]:
        assert [r["id"] for r in rows(supervisor, f"recalls/{case_id}/shipments")] == [sent["line_id"]]
    print(json.dumps({"blocked_lot": early, "recall_id": first_case, "replacement_lot": late,
                      "shipped_lot": sent_lot, "shipment_line_id": sent["line_id"], "second_recall_id": second_case}))


if __name__ == "__main__":
    main()
