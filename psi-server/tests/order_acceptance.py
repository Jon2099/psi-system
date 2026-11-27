"""Run the documented one-order inventory and receivables example against isolated test services."""
import argparse
from collections import Counter
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal
import json
import os
from urllib.parse import urlencode
import uuid

from shipment_roundtrip import Client, await_state, settle_bank


def rows(client, path, **filters):
    result = []
    while True:
        page = client.request(path + "?" + urlencode(filters))
        result.extend(page["items"])
        if not page.get("next_cursor"):
            return result
        filters["cursor"] = page["next_cursor"]


def place_order(actor, path, partner, day, stock, quantity, price):
    line = dict(stock, ordered=quantity, unit_qty=quantity, net_price_per_base=price)
    draft = actor.request(path, {"partner_id": partner, "business_date": day, "due_on": day,
                                 "lines": [line]}, status=201)
    path += "/" + draft["id"]
    actor.request(path + "/confirm", {"expected_version": draft["version"]})
    return actor.request(path)


def receive(buyer, warehouse, supplier, day, stock, identity, price):
    order = place_order(buyer, "purchase-orders", supplier, day, stock, "10", price)
    source, = order["lines"]
    doc = warehouse.request("receipts", {
        "business_date": day, "lines": [dict(identity, warehouse_id=stock["warehouse_id"],
            sku_id=stock["sku_id"], purchase_line_id=source["line_id"], base_qty="10")],
    }, status=201)
    path = "receipts/" + doc["id"]
    warehouse.request(path + "/post", {"expected_version": doc["version"]})
    booked = await_state(lambda: warehouse.request(path), "finance_status", "booked")
    line, = booked["lines"]
    assert line["target_quality"] == "qualified" and int(line["cost_minor"]) == int(price) * 1000
    return order["id"], booked["posting_id"], line["lot_id"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("psi", "finance", "org", "supplier", "customer", "warehouse", "sku", "unit",
                 "bank", "responsible-member"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()

    def client(service, role):
        return Client(getattr(args, service), args.org, os.environ[f"{service.upper()}_TEST_{role}_TOKEN"])

    buyer, sales, warehouse, quality, supervisor = (
        client("psi", role) for role in ("PURCHASER", "SALES", "WAREHOUSE", "QUALITY", "SUPERVISOR"))
    cashier, approver, allocator = (client("finance", role) for role in ("CASHIER", "APPROVER", "ALLOCATOR"))
    today = date.today().isoformat()
    stock = {"warehouse_id": args.warehouse, "sku_id": args.sku}
    order_stock = dict(stock, unit_code=args.unit)
    customer_filter = {"book": "customer", "partner_id": args.customer}
    assert not rows(warehouse, "inventory/balances", **stock), "use an unused warehouse/SKU combination"
    assert not rows(cashier, "open-items", **customer_filter), "use a customer with an empty ledger"

    prior, first_posting, lot = receive(buyer, warehouse, args.supplier,
        (date.today() - timedelta(days=1)).isoformat(), order_stock, {"internal_no": uuid.uuid4().hex}, "10")
    bucket, = rows(warehouse, "inventory/balances", **stock, lot_id=lot)
    bucket_id = bucket["id"]

    def check(on_hand, reserved, available, value_minor, due_minor):
        balance, = rows(warehouse, "inventory/balances", bucket_id=bucket_id)
        actual = tuple(Decimal(balance[k]) for k in ("on_hand", "reserved", "available_qty", "value_minor"))
        assert actual == (on_hand, reserved, available, value_minor), actual
        items = rows(cashier, "open-items", **customer_filter)
        due = sum(int(i["unapplied_minor"]) * {"debit": 1, "credit": -1}[i["direction"]] for i in items)
        assert due == due_minor, (items, due_minor)
        groups = rows(cashier, "reports/aging", **customer_filter, limit=1)
        assert sum(int(g["unapplied_minor"]) * {"debit": 1, "credit": -1}[g["direction"]] for g in groups) == due_minor
        for group in groups:
            evidence = rows(cashier, "open-items", **customer_filter, direction=group["direction"],
                            due_on=group["due_on"] or "undated", outstanding="true")
            assert len(evidence) == group["item_count"]
            for amount in ("original_minor", "applied_minor", "unapplied_minor"):
                assert sum(int(row[amount]) for row in evidence) == int(group[amount])


    check(10, 0, 10, 10000, 0)
    purchase, second_posting, second_lot = receive(buyer, warehouse, args.supplier, today,
                                                  order_stock, {"lot_id": lot}, "14")
    assert second_lot == lot
    check(20, 0, 20, 24000, 0)
    order = place_order(sales, "sales-orders", args.customer, today, order_stock, "8", "20")
    order_path = "sales-orders/" + order["id"]
    line, = order["lines"]
    reservation, = sales.request(order_path + "/reserve", {
        "expected_version": order["version"], "sales_line_id": line["line_id"], "quantity": "8",
    })["allocations"]
    check(20, 8, 12, 24000, 0)

    picked = dict(stock, reservation_id=reservation["reservation_id"], lot_id=lot, base_qty="8")
    shipment = warehouse.request("shipments", {"business_date": today, "lines": [picked]}, status=201)
    path = "shipments/" + shipment["id"]
    warehouse.request(path + "/post", {"expected_version": shipment["version"], "lines": [
        {"reservation_id": reservation["reservation_id"], "lot_id": lot, "actual_qty": "5"}]})
    shipped_doc = await_state(lambda: warehouse.request(path), "finance_status", "booked")
    shipped, = shipped_doc["lines"]
    check(15, 3, 12, 18000, 10000)
    debit, = rows(cashier, "open-items", posting_id=shipped_doc["posting_id"], line_id=shipped["line_id"])
    settlement = settle_bank(cashier, approver, allocator, args.bank, args.customer, debit,
                             debit["item_id"], "6000", "in")
    check(15, 3, 12, 18000, 4000)

    ret = warehouse.request("sales-returns", {"business_date": today, "lines": [
        dict(stock, original_line_id=shipped["line_id"], lot_id=lot, base_qty="1")]}, status=201)
    path = "sales-returns/" + ret["id"]
    warehouse.request(path + "/post", {"expected_version": ret["version"]})
    returned_doc = await_state(lambda: warehouse.request(path), "finance_status", "booked")
    returned, = returned_doc["lines"]
    assert returned["original_line_id"] == shipped["line_id"] and returned["lot_id"] == lot
    pending, = rows(warehouse, "inventory/balances", **stock, lot_id=lot, quality="pending")
    assert Decimal(pending["on_hand"]) == 1 and pending["value_minor"] == "1200"

    qc = quality.request("inspections", {
        "source_stock_line_id": returned["line_id"], "result": "退回商品复检合格",
        "inspected_at": datetime.now(timezone.utc).isoformat(), "qualified_qty": "1", "quarantined_qty": "0",
    }, status=201)
    inspected = quality.request("inspections/" + qc["id"] + "/post", {"expected_version": qc["version"]})
    pending, = rows(warehouse, "inventory/balances", bucket_id=pending["id"])
    assert Decimal(pending["on_hand"]) == 0 and pending["value_minor"] == "0"
    credit, = rows(cashier, "open-items", posting_id=returned_doc["posting_id"], line_id=returned["line_id"])
    assert credit["original_item_id"] == debit["item_id"]
    debit = allocator.request("open-items/" + debit["item_id"])
    offset = allocator.request("allocations", {
        "debit_item_id": debit["item_id"], "credit_item_id": credit["item_id"], "amount_minor": "2000",
        "expected_debit_version": debit["version"], "expected_credit_version": credit["version"],
    }, status=201)
    assert offset["debit"]["unapplied_minor"] == "2000" and offset["credit"]["unapplied_minor"] == "0"
    check(16, 3, 13, 19200, 2000)

    loss = warehouse.request("losses", {"business_date": today, "lines": [dict(stock, base_qty="2",
        lot_id=lot, loss_bucket_id=bucket_id, loss_reason_code="damaged", reason="验收盘查发现破损",
        evidence_ref="fixture:damaged-packages", responsible_member_id=args.responsible_member)]}, status=201)
    path = "losses/" + loss["id"]
    submitted = warehouse.request(path + "/submit", {"expected_version": loss["version"]})
    approved = supervisor.request(path + "/approve", {"expected_version": submitted["version"]})
    written_off = warehouse.request(path + "/post", {"expected_version": approved["version"]})
    loss_line, = warehouse.request(path)["lines"]
    check(14, 3, 11, 16800, 2000)
    line, = sales.request(order_path)["lines"]
    assert tuple(Decimal(line[k]) for k in ("ordered", "shipped", "returned", "reserved", "closed")) == (8, 5, 1, 3, 0)
    net_sales = int(shipped["amount_minor"]) - int(returned["amount_minor"])
    net_cost = int(shipped["cost_minor"]) - int(returned["cost_minor"])
    assert (net_sales, net_cost, net_sales - net_cost, int(loss_line["cost_minor"])) == (8000, 4800, 3200, 2400)

    # Count both inspection legs. Converting money to integer cents keeps all checks exact.
    def legs(entries):
        return Counter((e["posting_id"], Decimal(e["delta_qty"]), int(e["delta_value_minor"])) for e in entries)

    purchases = [(first_posting, 10, 10000), (second_posting, 10, 14000)]
    customer_legs = [(shipped_doc["posting_id"], -5, -6000), (returned_doc["posting_id"], 1, 1200),
                     (inspected["posting_id"], -1, -1200), (inspected["posting_id"], 1, 1200)]
    for filters in ({"sales_order_id": order["id"]}, {"customer_id": args.customer}):
        assert legs(rows(warehouse, "inventory/entries", **filters, limit=1)) == Counter(customer_legs)
    for po, entry in zip((prior, purchase), purchases):
        assert legs(rows(warehouse, "inventory/entries", purchase_order_id=po)) == Counter([entry])
    assert legs(rows(warehouse, "inventory/entries", supplier_id=args.supplier, **stock)) == Counter(purchases)
    stock_legs = legs(rows(warehouse, "inventory/entries", **stock, lot_id=lot))
    assert stock_legs == Counter(purchases + customer_legs + [(written_off["posting_id"], -2, -2400)])
    trace = rows(warehouse, f"lots/{lot}/trace", warehouse_id=args.warehouse, limit=2)
    traced_sales, = [e for e in trace if e["kind"] == "shipment"]
    assert traced_sales["id"] == shipped["line_id"] and traced_sales["customer_id"] == args.customer
    assert tuple(Decimal(traced_sales[k]) for k in ("shipped_qty", "returned_qty", "destroyed_qty", "outstanding_qty")) == (5, 1, 0, 4)
    assert legs(e for e in trace if e["kind"] == "movement") == stock_legs
    assert sum(Decimal(e["on_hand"]) for e in trace if e["kind"] == "balance") == 14
    held, = [e for e in trace if e["kind"] == "reservation"]
    assert held["id"] == reservation["reservation_id"] and Decimal(held["remaining_qty"]) == 3
    print(json.dumps({"order_id": order["id"], "lot_id": lot, "settlement_id": settlement,
                      "allocation_id": offset["allocation_id"], "loss_id": loss["id"],
                      "on_hand": 14, "value_minor": 16800, "receivable_minor": 2000,
                      "contribution_minor": net_sales - net_cost}, ensure_ascii=False))


if __name__ == "__main__":
    main()
