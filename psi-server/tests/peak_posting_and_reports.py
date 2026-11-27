"""Run posting and report workload at twice the supplied peak rates against test services."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta
from decimal import Decimal
from math import ceil
import json
import os
from threading import BoundedSemaphore
from time import monotonic, sleep
import uuid
from zoneinfo import ZoneInfo

from shipment_roundtrip import Client


def measure(executor, concurrency, events):
    permits = BoundedSemaphore(concurrency)
    started = monotonic()

    def run(kind, action, due):
        try:
            payload = action()
            return kind, (monotonic() - due) * 1000, payload, None
        except Exception as error:
            return kind, (monotonic() - due) * 1000, None, str(error)
        finally:
            permits.release()

    futures, missed = [], 0
    for offset, kind, action in events:
        due = started + offset
        sleep(max(0, due - monotonic()))
        if permits.acquire(blocking=False):
            futures.append(executor.submit(run, kind, action, due))
        else:
            missed += 1
    return [future.result() for future in futures], missed


def wait_for_finance(clients, posting_ids, timeout, concurrency):
    started = monotonic()
    pending = list(posting_ids)
    with ThreadPoolExecutor(min(concurrency, 8)) as executor:
        while pending and monotonic() - started < timeout:
            def status(item):
                number, posting = item
                return posting, clients[number % len(clients)].request(
                    f"trade-postings/{posting}")["finance_status"]

            remaining = []
            for posting, state in executor.map(status, enumerate(pending)):
                if state == "needs_review":
                    raise AssertionError(f"finance rejected posting {posting}")
                if state != "booked":
                    remaining.append(posting)
            pending = remaining
            if pending:
                sleep(0.25)
    return round(monotonic() - started, 3), len(pending)


def workload(args):
    run_id = uuid.uuid4().hex
    day = datetime.now(ZoneInfo(args.timezone)).date()
    buyers = [Client(api, args.org, os.environ["PSI_TEST_PURCHASER_TOKEN"]) for api in args.api]
    warehouse = [Client(api, args.org, os.environ["PSI_TEST_WAREHOUSE_TOKEN"]) for api in args.api]
    posts = args.seconds * 2 * args.peak_posting_rps
    reports = args.seconds * 2 * args.peak_report_rps
    stock = dict(warehouse_id=args.warehouse, sku_id=args.sku, unit_code=args.unit)
    order = buyers[0].request("purchase-orders", {
        "partner_id": args.supplier,
        "business_date": day.isoformat(),
        "due_on": day.isoformat(),
        "lines": [dict(stock, unit_qty=str(posts), ordered=str(posts), net_price_per_base="1.00")],
    }, status=201, key=f"{run_id}:purchase")
    path = f'purchase-orders/{order["id"]}'
    buyers[0].request(path + "/confirm", {"expected_version": order["version"]}, key=f"{run_id}:confirm")
    source, = buyers[0].request(path)["lines"]

    def prepare(n):
        operator = warehouse[n % len(warehouse)]
        receipt = operator.request("receipts", {
            "business_date": day.isoformat(),
            "lines": [{"warehouse_id": args.warehouse, "sku_id": args.sku,
                       "purchase_line_id": source["line_id"], "base_qty": "1"}],
        }, status=201, key=f"{run_id}:receipt:{n}")
        return operator, f'receipts/{receipt["id"]}/post', f"{run_id}:post:{n}"

    report = {"basis": "business_date", "start": day.isoformat(),
              "end": (day + timedelta(days=1)).isoformat(), "timezone": args.timezone,
              "warehouse_ids": [args.warehouse], "sku_ids": [args.sku]}

    with ThreadPoolExecutor(args.concurrency) as executor:
        fixtures = list(executor.map(prepare, range(posts)))

        def post_at(n):
            operator, endpoint, key = fixtures[n]
            return operator.request(endpoint, {"expected_version": 1}, key=key)

        def report_at(n):
            return warehouse[n % len(warehouse)].request("reports/inventory-period", report,
                                                        status=201, key=f"{run_id}:report:{n}")

        events = [(n / (2 * args.peak_posting_rps), "posting", lambda n=n: post_at(n))
                  for n in range(posts)]
        events += [(n / (2 * args.peak_report_rps), "report", lambda n=n: report_at(n))
                   for n in range(reports)]
        events.sort(key=lambda event: event[0])
        results, missed = measure(executor, args.concurrency, events)

    summary = {"purchase_order_id": order["id"], "seconds": args.seconds,
               "replicas": len(args.api), "missed_offers": missed,
               "errors": [error for _, _, _, error in results if error][:10]}
    for kind, offered in (("posting", posts), ("report", reports)):
        completed = sorted(ms for name, ms, _, err in results if name == kind and not err)
        summary[kind] = {"offered": offered, "completed": len(completed),
                         "p95_ms": round(completed[ceil(len(completed) * 0.95) - 1], 2) if completed else None}
    results = [body["posting_id"] for kind, _, body, err in results if kind == "posting" and not err]
    unique = len(set(results))
    received = buyers[0].request(path)["lines"][0]["received"]
    summary["distinct_posting_ids"] = unique
    summary["received_quantity"] = received
    if unique == posts:
        elapsed, pending = wait_for_finance(warehouse, results, args.finance_timeout, args.concurrency)
        summary["finance_drain_seconds"] = elapsed
        summary["finance_still_pending"] = pending
    print(json.dumps(summary, ensure_ascii=False))
    return (
        not missed and not summary["errors"] and unique == posts
        and summary["report"]["completed"] == reports
        and summary["posting"]["p95_ms"] <= args.posting_p95_ms
        and Decimal(received) == posts and summary["finance_still_pending"] == 0
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--api", action="append", required=True, help="Repeat the /api/v1 base URL for each replica")
    for name in ("org", "warehouse", "sku", "supplier", "unit"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--timezone", default="Asia/Shanghai")
    parser.add_argument("--seconds", type=int, required=True)
    parser.add_argument("--peak-posting-rps", type=int, required=True)
    parser.add_argument("--peak-report-rps", type=int, required=True)
    parser.add_argument("--concurrency", type=int, default=24)
    parser.add_argument("--posting-p95-ms", type=float, default=500)
    parser.add_argument("--finance-timeout", type=float, default=90)
    args = parser.parse_args()
    if min(args.seconds, args.peak_posting_rps, args.peak_report_rps, args.concurrency, args.posting_p95_ms, args.finance_timeout) <= 0:
        parser.error("rates, duration, concurrency and latency objective must be positive")
    raise SystemExit(0 if workload(args) else 1)


if __name__ == "__main__":
    main()
