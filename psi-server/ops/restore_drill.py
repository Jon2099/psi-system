"""Restore two PostgreSQL custom-format archives into a private temporary cluster and reconcile one organization."""
import argparse
import csv
from contextlib import contextmanager
from dataclasses import dataclass
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
from urllib.parse import quote
from typing import Callable
from uuid import UUID

SQL = Path(__file__).with_name("restore")


@contextmanager
def cluster(work, pg_bin):
    def binary(name):
        return str(pg_bin / name) if pg_bin else name

    env = {k: v for k, v in os.environ.items() if not k.startswith("PG")}
    env.update(PGHOST=str(work), PGUSER="restore_operator", PGPORT="5432", PGCLIENTENCODING="UTF8")
    def run(name, *args, **kwargs):
        return subprocess.run([binary(name), *args], env=env, check=True, **kwargs)

    data = work / "data"
    run("initdb", "-D", data, "-U", env["PGUSER"], "--no-locale", "-E", "UTF8", "-A", "trust", stdout=subprocess.DEVNULL)
    with (work / "postgres.log").open("w") as log:
        server = subprocess.Popen([binary("postgres"), "-D", data, "-c", "listen_addresses=",
                                   "-c", "unix_socket_directories=" + str(work), "-c", "unix_socket_permissions=0700"],
                                  stdout=log, stderr=log, env=env)
        try:
            deadline = time.monotonic() + 30
            while subprocess.run([binary("pg_isready"), "-q", "-d", "postgres"], env=env).returncode:
                if server.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("temporary PostgreSQL cluster did not become ready")
                time.sleep(0.1)
            yield run, env
        finally:
            server.terminate()
            server.wait(timeout=30)


def compare_lines(psi, finance, required_postings=()):
    checked = mismatches = 0
    examples = []
    required = {str(posting): {"psi", "finance"} for posting in required_postings}
    sides = ("psi", "finance")
    readers = [csv.DictReader(psi), csv.DictReader(finance)]
    if readers[0].fieldnames != readers[1].fieldnames:
        raise ValueError("trade projections have different columns")
    current = [next(reader, None) for reader in readers]
    while any(row is not None for row in current):
        keys = [(row["posting_id"], row["line_id"]) if row else None for row in current]
        key = min(v for v in keys if v is not None)
        if current[0] != current[1]:
            mismatches += 1
            if len(examples) < 10:
                fields = ([k for k in current[0] if current[0][k] != current[1][k]] if keys[0] == keys[1]
                          else ["missing_finance_line" if key == keys[0] else "missing_psi_line"])
                examples.append(dict(posting_id=key[0], line_id=key[1], fields=fields))
        for i, seen in enumerate(keys):
            if seen == key:
                missing = required.get(seen[0])
                if missing is not None and current[i]["finance_status"] == "booked":
                    missing.discard(sides[i])
                current[i] = next(readers[i], None)
        checked += 1
    result = dict(trade_lines=checked, mismatched_trade_lines=mismatches, trade_examples=examples)
    if required:
        result["missing_required_postings"] = [
            {"posting_id": posting, "missing_from": sorted(missing)}
            for posting, missing in sorted(required.items()) if missing
        ]
    return result


@dataclass
class Database:
    name: str
    run: Callable
    env: dict

    def query(self, sql_path, org, *args, **kwargs):
        return self.run("psql", "-X", "-q", "-v", "ON_ERROR_STOP=1", "-v", "org=" + org,
                        "-d", self.name, *args, "-f", sql_path, **kwargs)

    def finance_env(self, mode):
        user = quote(self.env["PGUSER"], safe="")
        db = quote(self.name, safe="")
        host = quote(self.env["PGHOST"], safe="")
        port = self.env["PGPORT"]
        return dict(self.env, FINANCE_DATABASE_URL=f"postgres://{user}@localhost:{port}/{db}?host={host}",
                    FINANCE_MODE=mode)


def verify_accounting(work, a, psi, finance):
    org = str(a.org)
    inventory = json.loads(psi.query(SQL / "inventory.sql", org, "-At", stdout=subprocess.PIPE).stdout)
    fin = subprocess.run([a.finance_bin, "check-balances", org], env=finance.finance_env(a.finance_mode),
                         check=True, stdout=subprocess.PIPE)
    ledger = json.loads(fin.stdout)
    finance_observed = finance.run(
        "psql", "-X", "-Atq", "-v", "ON_ERROR_STOP=1", "-v", "org=" + org, "-d", finance.name,
        input="SELECT EXISTS(SELECT FROM finance_member WHERE org_id=:'org' UNION ALL SELECT FROM clearing_item WHERE org_id=:'org');",
        text=True, stdout=subprocess.PIPE,
    ).stdout.strip() == "t"
    paths = [work / "psi.csv", work / "finance.csv"]
    for path, db, query in zip(paths, (psi, finance), ("psi_trade.sql", "finance_trade.sql")):
        with path.open("wb") as out:
            db.query(SQL / query, org, "--csv", stdout=out)
    with paths[0].open(newline="") as src, paths[1].open(newline="") as dst:
        trade = compare_lines(src, dst, getattr(a, "required_posting", ()))
    return dict(org_id=org, inventory=inventory, finance_org_observed=finance_observed,
                mismatched_finance_items=ledger["mismatched_items"], **trade)


def balances_match(result):
    inv = result["inventory"]
    return inv["org_exists"] and result["finance_org_observed"] and not any((
        inv["mismatched_buckets"], inv["mismatched_movements"],
        result["mismatched_trade_lines"], result["mismatched_finance_items"], result.get("missing_required_postings"),
    ))


def verify(work, a):
    start = time.monotonic()
    with cluster(work, a.pg_bin) as (run, env):
        for name, archive in [("psi", a.psi_archive), ("finance", a.finance_archive)]:
            run("createdb", name)
            run("pg_restore", "--exit-on-error", "--no-owner", "--no-acl", "-d", name, archive)
        restored = time.monotonic()
        result = verify_accounting(work, a, Database("psi", run, env), Database("finance", run, env))
    return dict(result, archive_restore_seconds=round(restored-start, 3),
                drill_seconds=round(time.monotonic()-start, 3))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--psi-archive", type=Path, required=True)
    p.add_argument("--finance-archive", type=Path, required=True)
    p.add_argument("--org", type=UUID, required=True)
    p.add_argument("--pg-bin", type=Path, help="Directory containing PostgreSQL 16 binaries")
    p.add_argument("--finance-bin", default=shutil.which("finance-server") or "finance-server")
    p.add_argument("--finance-mode", choices=("standard", "simulation"), default="standard")
    p.add_argument("--required-posting", type=UUID, action="append", default=[])
    a = p.parse_args()
    # PostgreSQL limits Unix socket path lengths. Use a short, private directory.
    with tempfile.TemporaryDirectory(prefix="psi-restore-", dir="/tmp") as directory:
        result = verify(Path(directory), a)
    print(json.dumps(result, ensure_ascii=False))
    if not balances_match(result):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
