"""Verify the inventory report immediately after the documented order acceptance case."""
import argparse
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal
from concurrent.futures import ThreadPoolExecutor
import json
import os
import uuid

from order_acceptance import rows
from shipment_roundtrip import Client


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("psi", "org", "warehouse", "sku"):
        parser.add_argument("--" + name, required=True)
    a = parser.parse_args()
    owner = Client(a.psi, a.org, os.environ["PSI_TEST_WAREHOUSE_TOKEN"])
    other = Client(a.psi, a.org, os.environ["PSI_TEST_SUPERVISOR_TOKEN"])
    end = datetime.now(timezone.utc) + timedelta(seconds=3)
    start = end - timedelta(days=1)
    body = dict(start=start.isoformat(), end=end.isoformat(), timezone="Asia/Shanghai",
                warehouse_ids=[a.warehouse], sku_ids=[a.sku])
    key = str(uuid.uuid4())
    path = "reports/inventory-period"
    with ThreadPoolExecutor(2) as pool:
        first, replay = pool.map(lambda _: owner.request(path, body, status=201, key=key), range(2))
    assert first == replay and first["scope"]["time_field"] == "stock_entry.posted_at"
    sku, = first["items"]
    expected = (0, 14, 16800, 2, 2400)
    assert tuple(Decimal(sku[k]) for k in ("opening_qty", "closing_qty", "closing_value_minor", "loss_qty", "loss_value_minor")) == expected, sku
    detail = path + "/" + first["id"]
    assert first == owner.request(detail)
    other.request(detail, status=404)
    other.request(detail + "/evidence", status=404)
    evidence = rows(owner, detail + "/evidence", limit=2)
    assert len(evidence) == first["evidence_count"] and len({e["entry_id"] for e in evidence}) == len(evidence)
    assert sum(Decimal(e["delta_qty"]) for e in evidence) == 14
    assert sum(int(e["delta_value_minor"]) for e in evidence) == 16800
    assert -sum(int(e["delta_value_minor"]) for e in evidence if e["loss"]) == 2400
    today = date.today()
    business = owner.request(path, dict(body, basis="business_date", start=today.isoformat(),
                             end=(today + timedelta(days=1)).isoformat()), status=201)
    business_sku, = business["items"]
    assert tuple(Decimal(business_sku[k]) for k in ("opening_qty", "opening_value_minor", "closing_qty", "closing_value_minor")) == (10, 10000, 14, 16800)
    cursor = owner.request(detail + "/evidence?limit=1")["next_cursor"]
    limited = other.request(path, body, status=201)
    assert not limited["cost_visible"] and "closing_value_minor" not in limited["items"][0]
    scoped = path + "/" + limited["id"] + "/evidence"
    assert all("delta_value_minor" not in e for e in rows(other, scoped, limit=2))
    other.request(scoped + "?cursor=" + cursor, status=400)
    print(json.dumps({"id": first["id"], "restricted": limited["id"], "cursor": cursor, "evidence_count": len(evidence)}))


if __name__ == "__main__":
    main()
