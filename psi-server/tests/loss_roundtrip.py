"""Post an approved one-unit loss against an isolated test organization's stock bucket."""
import argparse
import json
import os
import uuid
from concurrent.futures import ThreadPoolExecutor
from datetime import date
from decimal import Decimal
from urllib.parse import urlencode

from shipment_roundtrip import Client


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["psi", "org", "bucket", "responsible-member"]:
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    maker = Client(args.psi, args.org, os.environ["PSI_TEST_WAREHOUSE_TOKEN"])
    supervisor = Client(args.psi, args.org, os.environ["PSI_TEST_SUPERVISOR_TOKEN"])
    query = "inventory/balances?" + urlencode({"bucket_id": args.bucket})
    bucket, = maker.request(query)["items"]
    before = Decimal(bucket["on_hand"])
    assert before - Decimal(bucket["reserved"]) >= 1
    line = {"warehouse_id": bucket["warehouse_id"], "sku_id": bucket["sku_id"], "base_qty": "1",
            "loss_reason_code": "damaged", "reason": "破损报废联调", "evidence_ref": "fixture:damaged-package",
            "responsible_member_id": args.responsible_member}
    for field in ("serial_no", "lot_id"):
        if field in bucket:
            line[field] = bucket[field]
    body = {"business_date": date.today().isoformat(), "lines": [line]}
    doc = maker.request("losses", body, status=201)
    path = "losses/" + doc["id"]
    maker.request(path + "/submit", {"expected_version": 1}, status=422)
    line["loss_bucket_id"] = args.bucket
    edit = maker.request(path, dict(body, expected_version=1), method="PUT")
    submitted = maker.request(path + "/submit", {"expected_version": edit["version"]})
    assert "loss.approve" not in maker.request(path)["allowed_actions"]
    maker.request(path + "/approve", {"expected_version": submitted["version"]}, status=403)
    assert "loss.approve" in supervisor.request(path)["allowed_actions"]
    approved = supervisor.request(path + "/approve", {"expected_version": submitted["version"]})
    maker.request(path, dict(body, expected_version=approved["version"]), method="PUT", status=409)
    key = str(uuid.uuid4())
    with ThreadPoolExecutor(2) as pool:
        calls = [pool.submit(maker.request, path + "/post", {"expected_version": approved["version"]}, key=key) for _ in range(2)]
        posted, replay = [call.result() for call in calls]
    assert posted == replay and posted["status"] == "posted"
    view = maker.request(path)
    applied, = view["lines"]
    assert applied["quality"] == bucket["quality"] and view["approval_history"][-1]["reviewed_content"]["lines"][0]["loss_bucket_id"] == args.bucket
    page = maker.request("losses?" + urlencode({"status": "posted", "doc_no": doc["doc_no"], "warehouse_id": bucket["warehouse_id"]}))
    assert [v["id"] for v in page["items"]] == [doc["id"]]
    after, = maker.request(query)["items"]
    assert Decimal(after["on_hand"]) == before - 1 and before >= 1 and after["reserved"] == bucket["reserved"]
    entries = []
    filters = {"bucket_id": args.bucket, "limit": 100}
    while True:
        page = maker.request("inventory/entries?" + urlencode(filters))
        entries.extend(e for e in page["items"] if e["posting_id"] == posted["posting_id"])
        if not page.get("next_cursor"):
            break
        filters["cursor"] = page["next_cursor"]
    entry, = entries
    assert Decimal(entry["delta_qty"]) == -1 and entry["loss_reason_code"] == "damaged" and entry["id"] == applied["entry_id"]
    if "value_minor" in bucket:
        assert int(bucket["value_minor"]) - int(after["value_minor"]) == int(applied["cost_minor"]) == -int(entry["delta_value_minor"])
    else:
        assert "cost_minor" not in applied and "delta_value_minor" not in entry
    print(json.dumps({"loss_id": doc["id"], "posting_id": posted["posting_id"], "entry_id": entry["id"]}))


if __name__ == "__main__":
    main()
