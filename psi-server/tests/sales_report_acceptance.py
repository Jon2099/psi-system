"""Verify sales contribution against the documented order, returns, and warehouse loss."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal
import json
import os
import uuid

from order_acceptance import rows
from shipment_roundtrip import Client


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("psi", "org", "sku", "warehouse", "order", "customer"):
        parser.add_argument("--" + name, required=True)
    a = parser.parse_args()
    actor = Client(a.psi, a.org, os.environ["PSI_TEST_SALES_TOKEN"])
    limited = Client(a.psi, a.org, os.environ["PSI_TEST_SUPERVISOR_TOKEN"])
    day = date.today()
    body = dict(basis="business_date", start=day.isoformat(), end=(day + timedelta(days=1)).isoformat(),
                timezone="Asia/Shanghai", sku_ids=[a.sku], warehouse_ids=[a.warehouse])
    path = "reports/sales-contribution"
    key = str(uuid.uuid4())
    with ThreadPoolExecutor(2) as pool:
        report, replay = pool.map(lambda _: actor.request(path, body, key=key, status=201), range(2))
    assert report == replay and report["currency"] == "CNY"
    item, = report["items"]
    fields = ("ordered_qty", "confirmed_amount_minor", "net_sold_qty", "net_sales_minor",
              "sales_cost_minor", "contribution_minor", "loss_value_minor")
    assert tuple(Decimal(item[k]) for k in fields) == (8, 16000, 4, 8000, 4800, 3200, 2400), item
    detail = path + "/" + report["id"]
    assert actor.request(detail) == report
    limited.request(path, body, status=403)
    limited.request(detail, status=404)
    limited.request(detail + "/evidence", status=404)
    actor.request("reports/inventory-period/" + report["id"], status=404)
    evidence = rows(actor, detail + "/evidence", limit=1)
    by_source = {row["source"]: row for row in evidence}
    assert len(evidence) == len(by_source) == report["evidence_count"] == 4
    assert by_source["order_confirmed"]["order_id"] == a.order
    assert by_source["sales_return"]["original_line_id"] == by_source["shipment"]["doc_line_id"]
    assert sum(int(e.get("net_sales_minor", 0)) for e in evidence) == 8000
    assert sum(int(e.get("sales_cost_minor", 0)) for e in evidence) == 4800
    assert by_source["inventory_loss"]["loss_value_minor"] == "2400"
    assert all(e.get("warehouse_id") == a.warehouse for e in evidence)
    for group, field, expected in (("customer", "customer_id", a.customer), ("order", "order_id", a.order)):
        grouped = actor.request(path, dict(body, group_by=group), status=201)
        sale, loss = grouped["items"]
        assert sale[field] == expected and sale["contribution_minor"] == "3200" and "loss_value_minor" not in sale
        assert loss["unattributed_loss"] and loss["loss_value_minor"] == "2400" and field not in loss
        filtered = actor.request(path, dict(body, group_by=group, **{field: expected}), status=201)
        assert filtered["items"] == [sale] and filtered["evidence_count"] == 3
    by_wh, = actor.request(path, dict(body, group_by="warehouse"), status=201)["items"]
    assert by_wh["warehouse_id"] == a.warehouse and by_wh["contribution_minor"] == "3200"
    stamps = sorted(e["event_at"] for e in evidence)
    window = dict(body, basis="posted_at", start=stamps[0], end=stamps[-1])
    boundary = actor.request(path, window, status=201)
    assert boundary["evidence_count"] == 3 and boundary["items"][0]["loss_value_minor"] == "0"
    now = datetime.now(timezone.utc)
    empty = dict(body, basis="posted_at", start=now.isoformat(), end=(now + timedelta(hours=1)).isoformat())
    empty_item, = actor.request(path, empty, status=201)["items"]
    assert all(Decimal(empty_item[k]) == 0 for k in fields)
    actor.request(path, dict(body, order_id=a.order), key=key, status=409)
    actor.request(path, dict(body, order_id=str(uuid.uuid4())), status=404)
    actor.request(path, dict(body, unknown_metric="unknown"), status=400)
    print(json.dumps({"id": report["id"], "evidence_count": len(evidence), "confirmed_minor": 16000,
                      "net_sales_minor": 8000, "cost_minor": 4800, "contribution_minor": 3200, "loss_minor": 2400}))


if __name__ == "__main__":
    main()
