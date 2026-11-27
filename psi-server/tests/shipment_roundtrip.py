"""Exercise a partial shipment and settle its receivable against running test services."""
import argparse
import json
import os
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from datetime import date, timedelta
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen


class Client:
    def __init__(self, base, org, token):
        self.base = base.rstrip("/")
        self.headers = {"X-Org-Id": org, "Authorization": "Bearer " + token}

    def request(self, path, body=None, *, status=200, key=None, method=None):
        headers = self.headers.copy()
        data = None
        if body is not None:
            headers.update({"Content-Type": "application/json", "Idempotency-Key": key or str(uuid.uuid4())})
            data = json.dumps(body).encode()
        request = Request(f"{self.base}/{path}", headers=headers, data=data, method=method)
        try:
            response = urlopen(request, timeout=10)
        except HTTPError as error:
            response = error
        with response:
            value = json.load(response)
            if response.status != status:
                raise AssertionError(f"{path} HTTP {response.status}, expected {status}: {value}")
            return value


def await_state(read, field, expected):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        value = read()
        if value[field] == expected:
            return value
        if value[field] in {"failed", "review", "needs_review"}:
            raise AssertionError(f"{field}={value[field]}, expected {expected}")
        time.sleep(0.2)
    raise TimeoutError(f"{field}={value[field]}, expected {expected}")


def settle_bank(cashier, reviewer, allocator, account, customer, item, item_id, amount, direction):
    voucher = cashier.request("settlements", {
        "source": "bank", "bank_account_id": account, "bank_reference": str(uuid.uuid4()),
        "bank_business_date": (date.today() - timedelta(days=1)).isoformat(), "partner_id": customer,
        "book": "customer", "direction": direction, "currency": "CNY", "amount_minor": amount,
        "counterparty_name": "联调客户", "counterparty_last_four": "0420", "evidence_ref": "fixture:bank-slip",
    }, status=201)
    settlement = voucher["settlement_id"]
    reviewer.request(f"settlements/{settlement}/review", {"expected_version": 1, "decision": "approve"})
    preview = allocator.request(f"settlements/{settlement}/allocation-preview", {"item_ids": [item_id]})
    allocator.request(f"settlements/{settlement}/allocate", {
        "expected_settlement_version": preview["expected_settlement_version"],
        "items": [{"item_id": item_id, "amount_minor": amount, "expected_version": item["version"]}],
    }, status=201)
    return settlement


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["psi", "finance", "org", "customer", "warehouse", "sku", "unit"]:
        parser.add_argument("--" + name, required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--bank", help="Active bank account in the standard test ledger")
    mode.add_argument("--merchant", help="Merchant in the simulation test ledger")
    parser.add_argument("--with-return", action="store_true", help="Return one shipped unit and settle the customer credit")
    args = parser.parse_args()
    sales = Client(args.psi, args.org, os.environ["PSI_TEST_SALES_TOKEN"])
    warehouse = Client(args.psi, args.org, os.environ["PSI_TEST_WAREHOUSE_TOKEN"])
    cashier = Client(args.finance, args.org, os.environ["FINANCE_TEST_CASHIER_TOKEN"])
    reviewer = Client(args.finance, args.org, os.environ["FINANCE_TEST_APPROVER_TOKEN"])
    today = date.today().isoformat()

    order = sales.request("sales-orders", {
        "partner_id": args.customer, "business_date": today, "due_on": today,
        "lines": [{"warehouse_id": args.warehouse, "sku_id": args.sku, "unit_code": args.unit,
                   "unit_qty": "3", "ordered": "3", "net_price_per_base": "2.345"}],
    }, status=201)
    order_path = "sales-orders/" + order["id"]
    confirmed = sales.request(order_path + "/confirm", {"expected_version": order["version"]})
    draft = sales.request(order_path)
    assert draft["fulfillment_status"] == "pending"
    line = draft["lines"][0]
    reserved = sales.request(order_path + "/reserve", {
        "expected_version": confirmed["version"], "sales_line_id": line["line_id"], "quantity": "3",
    })
    allocation, = reserved["allocations"]
    reservation = allocation["reservation_id"]
    shipment = warehouse.request("shipments", {
        "business_date": today, "lines": [{"warehouse_id": args.warehouse, "sku_id": args.sku,
                                         "reservation_id": reservation, "base_qty": "3"}],
    }, status=201)
    path = "shipments/" + shipment["id"]
    pick = {"expected_version": shipment["version"], "lines": [{"reservation_id": reservation, "actual_qty": "2"}]}
    key = str(uuid.uuid4())
    with ThreadPoolExecutor(2) as pool:
        futures = [pool.submit(warehouse.request, path + "/post", pick, key=key) for _ in range(2)]
        first, replay = (job.result() for job in futures)
    assert first == replay and first["finance_status"] == "pending"
    booked = await_state(lambda: warehouse.request(path), "finance_status", "booked")
    shipped, = booked["lines"]
    assert shipped["base_qty"] == "2.000000" and shipped["amount_minor"] == "469"
    state = sales.request(order_path)
    assert state["fulfillment_status"] == "partially_fulfilled"
    fulfilled, = state["lines"]
    assert fulfilled["shipped"] == "2.000000" and fulfilled["reserved"] == "1.000000"
    held, = fulfilled["reservations"]
    sales.request("reservations/" + reservation + "/release", {
        "expected_version": held["version"], "expected_order_version": state["version"],
        "quantity": "1", "reason": "联调用例释放剩余预留",
    })

    posting_id = first["posting_id"]
    # Finance list filters are API contracts. Correlate the exact trade line as well as its posting.
    page = cashier.request("open-items?" + urlencode({"posting_id": posting_id}))
    item, = [entry for entry in page["items"] if entry["line_id"] == shipped["line_id"]]
    item_id = item["item_id"]
    detail = cashier.request("open-items/" + item_id)
    assert detail["book"] == "customer" and detail["unapplied_minor"] == "469"
    if args.bank:
        allocator = Client(args.finance, args.org, os.environ["FINANCE_TEST_ALLOCATOR_TOKEN"])
        settlement = settle_bank(cashier, reviewer, allocator, args.bank, args.customer, detail, item_id, "469", "in")
    else:
        instruction = cashier.request("fund-instructions", {
            "kind": "collection", "currency": "CNY", "amount_minor": "469", "merchant_id": args.merchant,
            "partner_id": args.customer, "counterparty_ref": str(uuid.uuid4()),
            "source_items": [{"item_id": item_id, "amount_minor": "469"}],
        }, status=202)
        funds_path = "fund-instructions/" + instruction["instruction_id"]
        reviewer.request(funds_path + "/approve", {"expected_version": 1}, status=202)
        settled = await_state(lambda: reviewer.request(funds_path), "status", "succeeded")
        settlement = settled["settlement_id"]
        assert settled["source_items"][0]["consumed_minor"] == "469"
        assert cashier.request("settlements/" + settlement)["simulated"] is True
    assert cashier.request("open-items/" + item_id)["unapplied_minor"] == "0"
    assert sales.request(order_path)["lines"][0]["shipped"] == "2.000000"
    proof = {"shipment_id": shipment["id"], "posting_id": posting_id, "finance_item_id": item_id, "settlement_id": settlement}
    if args.with_return:
        ret = warehouse.request("sales-returns", {
            "business_date": today, "lines": [{"warehouse_id": args.warehouse, "sku_id": args.sku,
                                               "original_line_id": shipped["line_id"], "base_qty": "1"}],
        }, status=201)
        ret_path = "sales-returns/" + ret["id"]
        key = str(uuid.uuid4())
        posted = warehouse.request(ret_path + "/post", {"expected_version": ret["version"]}, key=key)
        assert posted == warehouse.request(ret_path + "/post", {"expected_version": ret["version"]}, key=key)
        returned = await_state(lambda: warehouse.request(ret_path), "finance_status", "booked")
        returned_line, = returned["lines"]
        assert returned_line["quality"] == "pending" and returned_line["original_line_id"] == shipped["line_id"]
        assert returned_line["amount_minor"] == "235"
        result, = sales.request(order_path)["lines"]
        assert result["shipped"] == "2.000000" and result["returned"] == "1.000000"
        page = cashier.request("open-items?" + urlencode({"posting_id": posted["posting_id"]}))
        credit, = [i for i in page["items"] if i["line_id"] == returned_line["line_id"]]
        credit_id = credit["item_id"]
        detail = cashier.request("open-items/" + credit_id)
        assert detail["book"] == "customer" and detail["unapplied_minor"] == "235"
        if args.bank:
            refund_id = settle_bank(cashier, reviewer, allocator, args.bank, args.customer, detail, credit_id, "235", "out")
        else:
            refund = cashier.request("fund-instructions", {
                "kind": "refund", "currency": "CNY", "amount_minor": "235", "merchant_id": args.merchant,
                "partner_id": args.customer, "counterparty_ref": args.customer, "original_payment_id": settled["operation_id"],
                "refund_reason": "客户部分退货", "source_items": [{"item_id": credit_id, "amount_minor": "235"}],
            }, status=202)
            refund_path = "fund-instructions/" + refund["instruction_id"]
            reviewer.request(refund_path + "/approve", {"expected_version": 1}, status=202)
            refunded = await_state(lambda: reviewer.request(refund_path), "status", "succeeded")
            refund_id = refunded["settlement_id"]
            assert refunded["source_items"][0]["consumed_minor"] == "235"
        assert cashier.request("open-items/" + credit_id)["unapplied_minor"] == "0"
        proof.update(return_id=ret["id"], credit_id=credit_id, refund_settlement_id=refund_id)
    print(json.dumps(proof, ensure_ascii=False))


if __name__ == "__main__":
    main()
