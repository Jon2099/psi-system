"""Dispatch ten units, receive eight and write off two through an independently approved transit loss."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal, ROUND_HALF_UP
import json
import os
from uuid import uuid4

from order_acceptance import rows
from shipment_roundtrip import Client


def check_serial(sender, receiver, args, day):
    unit, = rows(sender, "inventory/balances", bucket_id=args.serial_bucket)
    serial = unit["serial_id"]
    assert unit["warehouse_id"] == args.source and Decimal(unit["on_hand"]) == 1
    trace_path = "serials/" + serial + "/trace"
    assert sender.request(trace_path)["serial"]["serial_no"] == unit["serial_no"]
    sender.request("lots/" + serial + "/trace", status=404)
    draft = sender.request("transfers", {"source_warehouse_id": args.source, "destination_warehouse_id": args.destination,
                           "business_date": day, "lines": [{"bucket_id": args.serial_bucket, "base_qty": "1"}]}, status=201)
    path = "transfers/" + draft["id"]
    sender.request(path + "/dispatch", {"expected_version": 1})
    trace = receiver.request(trace_path)
    assert any(r["kind"] == "in_transit" and r["doc_id"] == draft["id"] for r in trace["items"])
    received = receiver.request(path + "/receive", {"expected_version": 1, "dispatch_line_id": draft["line_ids"][0],
                                "base_qty": "1", "business_date": day}, status=201)
    trace = receiver.request(trace_path)
    assert "lot_id" not in trace["serial"] and "recall_status" not in trace["serial"]
    assert any(r["kind"] == "movement" and r["doc_id"] == received["id"] for r in trace["items"])
    assert not any(r["kind"] == "in_transit" for r in trace["items"])
    stock, = [r for r in trace["items"] if r["kind"] == "balance" and Decimal(r["on_hand"]) > 0]
    assert stock["warehouse_id"] == args.destination and Decimal(stock["on_hand"]) == 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("psi", "org", "source", "destination", "bucket", "responsible-member"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--serial-bucket", help="Also transfer and trace one existing serialized unit")
    a = parser.parse_args()
    sender = Client(a.psi, a.org, os.environ["PSI_TEST_WAREHOUSE_TOKEN"])
    receiver = Client(a.psi, a.org, os.environ["PSI_TEST_RECEIVER_TOKEN"])
    supervisor = Client(a.psi, a.org, os.environ["PSI_TEST_SUPERVISOR_TOKEN"])
    before, = rows(sender, "inventory/balances", bucket_id=a.bucket)
    assert before["warehouse_id"] == a.source and Decimal(before["available_qty"]) >= 10
    total = (10 * Decimal(before["value_minor"]) / Decimal(before["on_hand"])).quantize(Decimal("1"), rounding=ROUND_HALF_UP)
    day = date.today().isoformat()
    def report(key_client, **scope):
        now = datetime.now(timezone.utc)
        body = {"start": (now-timedelta(days=1)).isoformat(), "end": (now+timedelta(seconds=1)).isoformat(),
                "timezone": "Asia/Shanghai", "sku_ids": [before["sku_id"]], "include_transit": True, **scope}
        return key_client.request("reports/inventory-period", body, status=201)["items"][0]

    both = {"warehouse_ids": [a.source, a.destination]}
    physical = {"include_transit": False, "warehouse_ids": [a.source]}
    both_visible = set(both["warehouse_ids"]).issubset(supervisor.request("me/access")["warehouse_ids"])
    prior = report(supervisor, **both) if both_visible else None
    source_before = report(sender, **physical)
    draft = sender.request("transfers", {"business_date": day, "source_warehouse_id": a.source,
                           "destination_warehouse_id": a.destination, "lines": [{"bucket_id": a.bucket, "base_qty": "10"}]}, status=201)
    path = "transfers/" + draft["id"]
    line, = draft["line_ids"]
    dispatched = sender.request(path + "/dispatch", {"expected_version": 1})
    transit = sender.request(path)
    assert dispatched["posting_id"] == transit["posting_id"] and transit["progress"] == "in_transit"
    assert int(transit["lines"][0]["in_transit_value_minor"]) == total
    assert any(v["id"] == draft["id"] for v in rows(receiver, "transfers", status="in_transit", warehouse_id=a.destination))

    if prior:
        all_after = report(supervisor, **both)
        assert all(Decimal(prior[k]) == Decimal(all_after[k]) for k in ("inbound_qty", "outbound_qty"))
    source_after = report(sender, **physical)
    assert Decimal(source_after["outbound_qty"]) - Decimal(source_before["outbound_qty"]) == 10
    travelling = report(sender)
    assert Decimal(travelling["closing_in_transit_qty"]) >= 10 and int(travelling["closing_in_transit_value_minor"]) >= total
    def portion(version, qty):
        return dict(dispatch_line_id=line, expected_version=version, base_qty=str(qty), business_date=day)

    key = str(uuid4())
    with ThreadPoolExecutor(2) as pool:
        x, y = pool.map(lambda _: receiver.request(path + "/receive", portion(1, 3), key=key, status=201), range(2))
    assert x == y and x["line_version"] == 2 and x["quality"] == before["quality"]
    receiver.request(path + "/receive", portion(1, 5), status=409)
    receiver.request(path + "/receive", portion(2, 8), status=409)
    receiver.request(path + "/receive", portion(2, 5), status=201)
    arrived = supervisor.request(path)["lines"][0]
    cost = (8 * total / 10).quantize(Decimal("1"), rounding=ROUND_HALF_UP)
    assert Decimal(arrived["remaining_qty"]) == 2 and int(arrived["in_transit_value_minor"]) == total - cost
    assert sum(int(l["value_minor"]) for l in arrived["legs"]) == cost
    loss = receiver.request(path + "/losses", dict(portion(3, 2), reason="签收短少两件", evidence_ref="test:delivery-note",
                                                  responsible_member_id=a.responsible_member), status=201)
    losses = "losses/" + loss["id"]
    assert supervisor.request(losses)["lines"][0]["dispatch_line_id"] == line
    assert "loss.edit" not in receiver.request(losses)["allowed_actions"]
    receiver.request(losses + "/submit", {"expected_version": 1})
    receiver.request(losses + "/approve", {"expected_version": 2}, status=403)
    assert Decimal(receiver.request(path)["lines"][0]["remaining_qty"]) == 2
    supervisor.request(losses + "/approve", {"expected_version": 2})
    key = str(uuid4())
    with ThreadPoolExecutor(2) as pool:
        x, y = pool.map(lambda _: receiver.request(losses + "/post", {"expected_version": 3}, key=key), range(2))
    assert x == y
    finished = supervisor.request(path)
    final, = finished["lines"]
    assert finished["progress"] == "completed" and final["version"] == 4
    assert tuple(Decimal(final[k]) for k in ("received_qty", "sent_back_qty", "lost_qty", "remaining_qty")) == (8, 0, 2, 0)
    assert int(final["in_transit_value_minor"]) == 0
    assert sum(int(l["value_minor"]) for l in final["legs"]) == total
    assert supervisor.request(losses)["lines"][0]["cost_minor"] == str(int(total - cost))
    assert any(r["id"] == draft["id"] for r in rows(receiver, "transfers", status="completed", doc_no=draft["doc_no"]))
    ending = report(sender)
    assert Decimal(ending["closing_in_transit_qty"]) == Decimal(travelling["closing_in_transit_qty"]) - 10
    if prior:
        final_scope = report(supervisor, **both)
        assert Decimal(final_scope["inbound_qty"]) == Decimal(prior["inbound_qty"])
        assert Decimal(final_scope["outbound_qty"]) - Decimal(prior["outbound_qty"]) == 2
    if before["tracking_mode"] == "lot":
        trace = supervisor.request("lots/" + before["lot_id"] + "/trace")
        assert any(r["kind"] == "transit_loss" and r["dispatch_line_id"] == line and r["doc_id"] == loss["id"]
                   for r in trace["items"])
    if a.serial_bucket:
        check_serial(sender, receiver, a, day)
    print(json.dumps({"transfer_id": draft["id"], "line_id": line, "loss_id": loss["id"], "dispatched_minor": int(total),
                      "received_minor": int(cost), "lost_minor": int(total-cost)}))


if __name__ == "__main__":
    main()
