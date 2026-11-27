"""Exercise blind stock counts with an operator and an independent cost-authorized supervisor.
Use a test warehouse and an integer-scale lot SKU with qualified, unreserved stock.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import date
from decimal import Decimal, ROUND_HALF_UP
import json
import os
from uuid import uuid4

from order_acceptance import rows
from shipment_roundtrip import Client


def number(value):
    return format(Decimal(value).normalize(), "f")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("psi", "org", "warehouse", "sku"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    op = Client(args.psi, args.org, os.environ["PSI_TEST_WAREHOUSE_TOKEN"])
    supervisor = Client(args.psi, args.org, os.environ["PSI_TEST_SUPERVISOR_TOKEN"])
    target = {"warehouse_id": args.warehouse, "sku_id": args.sku}

    def create():
        doc = op.request("counts", {"business_date": date.today().isoformat(), "scopes": [target]}, status=201)
        return "counts/" + doc["id"]

    def record(path, version, readings):
        return op.request(path + "/results", {"expected_version": version, "results": readings}, method="PUT")

    def quantities():
        return {r["id"]: r for r in rows(supervisor, "inventory/balances", **target)}

    before = quantities()
    bucket = next(b for b in before.values() if b["quality"] == "qualified"
                  and Decimal(b["on_hand"]) - Decimal(b["reserved"]) >= 1)
    doc, overlap = create(), create()
    op.request(doc + "/freeze", {"expected_version": 1})
    op.request(overlap + "/freeze", {"expected_version": 1}, status=409)
    blind = op.request(doc)
    assert blind["coverage"] == "full" and all(row["actual_qty"] is None and "book_qty" not in row
                                               and "difference" not in row for row in blind["lines"])
    assert {row["bucket_id"] for row in blind["lines"]} == set(before)
    assert all(b["frozen"] and Decimal(b["available_qty"]) == 0 for b in quantities().values())
    supervisor.request(doc + "/confirm", {"expected_version": 2, "reason": "清点尚未完成"}, status=409)
    readings = [{"scope_id": row["scope_id"], "bucket_id": row["bucket_id"],
                 "actual_qty": number(Decimal(before[row["bucket_id"]]["on_hand"]) - (row["bucket_id"] == bucket["id"]))}
                for row in blind["lines"]]
    record(doc, 2, readings)
    supervisor.request(doc + "/confirm", {"expected_version": 3, "reason": "存在盘亏"}, status=409)
    new = op.request(doc + "/discoveries", {"expected_version": 3, "scope_id": blind["scopes"][0]["scope_id"],
                     "actual_qty": "2", "quality": "pending", "internal_no": uuid4().hex}, status=201)
    op.request(doc + "/submit", {"expected_version": 4})
    assert all("book_qty" not in row for row in op.request(doc)["lines"])
    reviewed = supervisor.request(doc)
    assert all("book_qty" in row for row in reviewed["lines"])
    approval = {"expected_version": 5, "estimates": [{"bucket_id": new["bucket_id"], "value_minor": "333"}]}
    op.request(doc + "/approve", approval, status=403)
    supervisor.request(doc + "/approve", {"expected_version": 5}, status=422)
    supervisor.request(doc + "/approve", approval)
    supervisor.request(doc + "/withdraw-approval", {"expected_version": 6, "reason": "重新核实估价"})
    assert all("estimated_value_minor" not in r for r in supervisor.request(doc)["lines"])
    op.request(doc + "/submit", {"expected_version": 7})
    approval["expected_version"] = 8
    supervisor.request(doc + "/approve", approval)
    key = str(uuid4())
    with ThreadPoolExecutor(2) as pool:
        first, replay = pool.map(lambda _: op.request(doc + "/post", {"expected_version": 9}, key=key), range(2))
    assert first == replay and first["status"] == "posted"
    after = quantities()
    cost = (Decimal(bucket["value_minor"]) / Decimal(bucket["on_hand"])).quantize(Decimal("1"), rounding=ROUND_HALF_UP)
    assert Decimal(after[bucket["id"]]["on_hand"]) == Decimal(bucket["on_hand"]) - 1
    assert Decimal(after[bucket["id"]]["value_minor"]) == Decimal(bucket["value_minor"]) - cost
    assert int(after[new["bucket_id"]]["value_minor"]) == 333 and Decimal(after[new["bucket_id"]]["on_hand"]) == 2
    assert all(not b["frozen"] for b in after.values())
    posted = supervisor.request(doc)
    assert sorted(int(r["delta_value_minor"]) for r in posted["lines"] if "entry_id" in r) == [-cost, 333]
    assert posted["posting_id"] == first["posting_id"] and posted["scopes"][0]["state"] == "released"

    op.request(overlap + "/freeze", {"expected_version": 1})
    equal = [{"scope_id": r["scope_id"], "bucket_id": r["bucket_id"], "actual_qty": number(after[r["bucket_id"]]["on_hand"])}
             for r in op.request(overlap)["lines"]]
    record(overlap, 2, equal)
    op.request(overlap + "/confirm", {"expected_version": 3, "reason": "自审"}, status=403)
    op.request(overlap + "/submit", {"expected_version": 3}, status=409)
    body = {"expected_version": 3, "reason": "复核清点一致"}
    key = str(uuid4())
    with ThreadPoolExecutor(2) as pool:
        a, b = pool.map(lambda _: supervisor.request(overlap + "/confirm", body, key=key), range(2))
    assert a == b and a["status"] == "completed_no_adjustment" and "posting_id" not in a
    cancel = create()
    op.request(cancel + "/freeze", {"expected_version": 1})
    row = op.request(cancel)["lines"][0]
    record(cancel, 2, [{"scope_id": row["scope_id"], "bucket_id": row["bucket_id"], "actual_qty": "0"}])
    supervisor.request(cancel + "/cancel", {"expected_version": 3, "reason": "选错盘点范围"})
    cancelled = supervisor.request(cancel)
    assert cancelled["scopes"][0]["released_reason"] == "选错盘点范围" and "posting_id" not in cancelled
    assert Decimal(next(r["actual_qty"] for r in cancelled["lines"] if r["bucket_id"] == row["bucket_id"])) == 0
    assert after == quantities()
    assert any(r["id"] == first["id"] for r in rows(op, "counts", warehouse_id=args.warehouse, status="posted", doc_no=posted["doc_no"]))
    print(json.dumps({"posted": first["id"], "posting_id": first["posting_id"], "confirmed": a["id"], "cancelled": cancelled["id"]}))


if __name__ == "__main__":
    main()
