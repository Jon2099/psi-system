"""Verify the five PSI tools as the delegated operator of the numerical order acceptance case."""
import argparse
from datetime import datetime, timedelta, timezone
from decimal import Decimal
import json
import os
import ssl
from urllib.request import Request, urlopen


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("endpoint", "ca", "cert", "key", "warehouse", "sku", "lot", "sales-order", "member"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    context = ssl.create_default_context(cafile=args.ca)
    context.load_cert_chain(args.cert, args.key)
    headers = {
        "Authorization": "Bearer " + os.environ["PSI_TEST_MCP_TOKEN"],
        "MCP-Protocol-Version": "2025-11-25",
        "Accept": "application/json, text/event-stream",
        "Content-Type": "application/json",
    }

    def rpc(method, params):
        message = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
        request = Request(args.endpoint, data=json.dumps(message).encode(), headers=headers)
        with urlopen(request, timeout=10, context=context) as response:
            assert response.headers.get("Cache-Control") == "no-store"
            envelope = json.load(response)
        assert "result" in envelope, envelope.get("error")
        return envelope["result"]

    def call(name, **arguments):
        result = rpc("tools/call", {"name": name, "arguments": arguments})
        assert not result.get("isError"), name
        data = result["structuredContent"]
        assert data["source"] == "psi-server" and data["read_at"]
        assert json.loads(result["content"][0]["text"]) == data
        return data

    initialize = rpc("initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                                    "clientInfo": {"name": "psi-acceptance", "version": "1"}})
    assert initialize["protocolVersion"] == "2025-11-25"
    names = {tool["name"] for tool in rpc("tools/list", {})["tools"]}
    assert names == {"inventory_period_summary", "inventory_evidence_page", "lot_trace",
                     "order_fulfillment", "psi_member_scope", "inventory_loss_ranking", "inventory_catalogue_match",
                     "psi_self_organization", "purchase_order_candidates"}

    end = datetime.now(timezone.utc)
    summary = call("inventory_period_summary", start=(end - timedelta(days=1)).isoformat(),
                   end=end.isoformat(), timezone="Asia/Shanghai", warehouse_ids=[args.warehouse],
                   sku_ids=[args.sku])
    assert summary["time_basis"] == "posting.posted_at"
    row, = summary["rows"]
    assert summary["coverage"] == "complete" and summary["warehouse_ids"] == [args.warehouse]
    assert summary["source_watermark"] and summary["currency"] == "CNY"
    assert tuple(Decimal(row[k]) for k in ("closing_qty", "closing_value_minor", "loss_qty",
                                           "loss_value_minor")) == (14, 16800, 2, 2400)
    grouped = call("inventory_period_summary", start=(end - timedelta(days=1)).isoformat(),
                   end=end.isoformat(), timezone="Asia/Shanghai", warehouse_ids=[args.warehouse],
                   sku_ids=[args.sku], group_by="warehouse")
    assert grouped["scope"]["group_by"] == "warehouse"
    warehouse_row, = grouped["rows"]
    assert warehouse_row["warehouse_id"] == args.warehouse and warehouse_row["warehouse_code"]
    assert {k: v for k, v in warehouse_row.items() if not k.startswith("warehouse_")} == row
    grouped_page = call("inventory_evidence_page", evidence_ref=grouped["evidence_ref"], limit=1)
    assert grouped_page["scope"] == grouped["scope"]
    open_period = call("inventory_period_summary", start=(end - timedelta(days=1)).isoformat(),
                       end=(end + timedelta(days=1)).isoformat(), timezone="Asia/Shanghai",
                       warehouse_ids=[args.warehouse], sku_ids=[args.sku])
    assert open_period["coverage"] == "partial" and "PERIOD_NOT_CLOSED" in open_period["missing"]
    assert "closing_qty" not in open_period["rows"][0]
    open_page = call("inventory_evidence_page", evidence_ref=open_period["evidence_ref"], limit=1)
    assert open_page["coverage"] == "partial" and open_page["covered_until"] == open_period["covered_until"]
    opts = {"evidence_ref": summary["evidence_ref"], "limit": 2}
    entries = {}
    while True:
        page = call("inventory_evidence_page", **opts)
        assert page["source_watermark"] == summary["source_watermark"]
        assert page["read_at"] == summary["read_at"] and page["scope"] == summary["scope"]
        for entry in page["items"]:
            assert entry["entry_id"] not in entries
            entries[entry["entry_id"]] = entry
        if not page["next_cursor"]:
            break
        opts["cursor"] = page["next_cursor"]
    assert len(entries) == summary["evidence_count"]
    assert sum(Decimal(e["delta_qty"]) for e in entries.values()) == 14
    assert sum(int(e["delta_value_minor"]) for e in entries.values()) == 16800
    assert -sum(int(e["delta_value_minor"]) for e in entries.values() if e["loss"]) == 2400
    loss_entries = {}
    loss_page = {"evidence_ref": summary["evidence_ref"], "row_kind": "net_loss", "limit": 1}
    while True:
        page = call("inventory_evidence_page", **loss_page)
        assert page["row_kind"] == "net_loss"
        assert page["source_watermark"] == summary["source_watermark"]
        assert page["read_at"] == summary["read_at"] and page["scope"] == summary["scope"]
        for entry in page["items"]:
            assert entry["entry_id"] not in loss_entries and entry["doc_kind"] in ("loss", "reversal")
            loss_entries[entry["entry_id"]] = entry
        if not page["next_cursor"]:
            break
        loss_page["cursor"] = page["next_cursor"]
    assert loss_entries == {key: entry for key, entry in entries.items() if entry["loss"]}
    wrong_cursor = {**opts, "row_kind": "net_loss"}
    assert rpc("tools/call", {"name": "inventory_evidence_page", "arguments": wrong_cursor})["isError"]
    shipment, = (entry for entry in entries.values() if entry["doc_kind"] == "shipment")
    returned, = (entry for entry in entries.values() if entry["doc_kind"] == "sales_return")
    assert returned["original_line_id"] == shipment["doc_line_id"]

    trace = call("lot_trace", lot_id=args.lot, warehouse_ids=[args.warehouse])
    assert trace["lot"]["lot_id"] == args.lot and trace["lot"]["sku_id"] == args.sku
    order = call("order_fulfillment", order_id=args.sales_order, order_kind="sales")
    line, = order["rows"]
    assert tuple(Decimal(line[k]) for k in ("ordered_qty", "fulfilled_qty", "returned_qty",
                                            "remaining_qty")) == (8, 5, 1, 3)
    assert line["base_unit"] == row["base_unit"]
    assert {p["kind"] for p in line["postings"]} == {"shipment", "sales_return"}
    assert all(p["finance_status"] == "booked" and p["posting_id"] and p["line_id"] for p in line["postings"])

    member = call("psi_member_scope", member_id=args.member, include_target_ref=True)
    assert member["member_id"] == args.member and member["target_ref"].startswith("psi-server:")
    assert member["warehouse_ids_complete"] and "subject" not in member
    print(json.dumps({"tools": len(names), "inventory_evidence_rows": len(entries),
                      "fulfillment_postings": len(line["postings"])}))


if __name__ == "__main__":
    main()
