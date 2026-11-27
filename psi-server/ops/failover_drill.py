"""Exercise PSI primary fencing, standby promotion and application reconnect in an isolated fixture."""

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from datetime import datetime
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlsplit
from urllib.request import urlopen
from uuid import uuid4
from zoneinfo import ZoneInfo

from restore_drill import Database, balances_match, verify_accounting

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "psi-server/tests"))
from order_acceptance import place_order
from shipment_roundtrip import Client

OWNER = "drill_owner"
ISSUER = "https://failover.psi.test"
ENV = {"PATH": os.environ.get("PATH", os.defpath), "RUST_LOG": "warn"}


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(*command, env=ENV, timeout=30, **kwargs):
    return subprocess.run(command, env=env, timeout=timeout, check=True, **kwargs)


def await_value(read, accept, *, timeout, label):
    deadline = time.monotonic() + timeout
    while True:
        value = read()
        if accept(value):
            return value
        if time.monotonic() >= deadline:
            raise RuntimeError(f"{label}: {value!r}")
        time.sleep(0.1)


class Postgres:
    def __init__(self, stack, pg_bin, work, timeout):
        self.bin = pg_bin
        self.work = work
        self.work.mkdir(mode=0o700)
        self.data = self.work / "data"
        self.timeout = timeout
        self.env = dict(ENV, PGHOST=str(work), PGPORT="5432", PGUSER=OWNER, PGCLIENTENCODING="UTF8")
        stack.callback(self.stop)

    def command(self, name, *args, **kwargs):
        return run(self.bin / name, *args, env=self.env, timeout=self.timeout + 5, **kwargs)

    def init(self):
        self.command("initdb", "-D", self.data, "-U", OWNER, "--no-locale", "-E", "UTF8", "-A", "trust",
                     stdout=subprocess.DEVNULL)

    def follow(self, primary):
        self.command("pg_basebackup", "-h", primary.work, "-D", self.data, "--wal-method=stream",
                     "--write-recovery-conf", "--checkpoint=fast", stdout=subprocess.DEVNULL)

    def start(self):
        options = f"-c listen_addresses='' -c unix_socket_directories={self.work} -c unix_socket_permissions=0700"
        self.command("pg_ctl", "-D", self.data, "-l", self.work / "postgres.log", "-o", options,
                     "-t", str(self.timeout), "-w", "start", stdout=subprocess.DEVNULL)

    def stop(self, mode="fast"):
        if (self.data / "postmaster.pid").exists():
            self.command("pg_ctl", "-D", self.data, "-m", mode, "-t", str(self.timeout), "-w", "stop",
                         stdout=subprocess.DEVNULL)

    def promote(self):
        self.command("pg_ctl", "-D", self.data, "-t", str(self.timeout), "-w", "promote",
                     stdout=subprocess.DEVNULL)

    def sql(self, name, script):
        return self.command("psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-d", name, "-c", script,
                            text=True, stdout=subprocess.PIPE).stdout.strip()

    def responds(self):
        return subprocess.run([self.bin / "pg_isready", "-q", "-d", "postgres", "-t", "1"],
                              env=self.env, timeout=3).returncode == 0

    def database(self, name):
        return Database(name, self.command, self.env)


def dsn(directory, database, user=OWNER):
    return f"postgres://{user}@localhost:5432/{database}?host={quote(str(directory), safe='')}"


def free_ports(count):
    with ExitStack() as stack:
        listeners = [stack.enter_context(socket.socket()) for _ in range(count)]
        for listener in listeners:
            listener.bind(("127.0.0.1", 0))
        return [listener.getsockname()[1] for listener in listeners]


def listen(port):
    return f"127.0.0.1:{port}"


def start_service(stack, program, settings, directory, name):
    log = stack.enter_context((directory / f"{name}.log").open("w"))
    process = subprocess.Popen([program], env=dict(ENV, **settings), stdout=log, stderr=log)

    def stop():
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)

    stack.callback(stop)
    return process


def http_status(url):
    try:
        with urlopen(url, timeout=5) as response:
            return response.status
    except HTTPError as error:
        return error.code
    except (URLError, TimeoutError, ConnectionError):
        return 0


def tls_fixture(work):
    def openssl(*args):
        return run("openssl", *args, cwd=work, stderr=subprocess.PIPE, stdout=subprocess.PIPE).stdout

    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
            "-subj", "/CN=PSI Failover Drill", "-keyout", "ca.key", "-out", "ca.crt")
    for name, san, purpose in [
        ("server", "DNS:localhost,IP:127.0.0.1", "serverAuth"),
        ("psi", "URI:spiffe://psi.local/psi-server", "clientAuth"),
        ("finance", "IP:127.0.0.1,URI:spiffe://psi.local/finance-server", "clientAuth,serverAuth"),
    ]:
        (work / "cert-ext").write_text(f"basicConstraints=CA:FALSE\nsubjectAltName={san}\nextendedKeyUsage={purpose}\n")
        openssl("req", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={name}",
                "-keyout", f"{name}.key", "-out", f"{name}.csr")
        openssl("x509", "-req", "-in", f"{name}.csr", "-CA", "ca.crt", "-CAkey", "ca.key",
                "-CAcreateserial", "-out", f"{name}.crt", "-days", "2", "-extfile", "cert-ext")
    openssl("genrsa", "-out", "sign.key", "2048")
    openssl("rsa", "-in", "sign.key", "-pubout", "-out", "sign.pub")
    (work / "cursor.key").write_bytes(secrets.token_bytes(32))


def token(work, kid, subject, session, grant):
    def encode(value):
        return base64.urlsafe_b64encode(value).rstrip(b"=")

    now = int(time.time())
    header = {"typ": "at+jwt", "alg": "RS256", "kid": kid}
    payload = dict(iss=ISSUER, sub=subject, aud="psi-api", iat=now, exp=now + 240,
                   sid=session, grant_id=grant, jti=str(uuid4()), client_id="stock", scope="openid")
    message = b".".join(encode(json.dumps(value).encode()) for value in (header, payload))
    signature = run("openssl", "dgst", "-sha256", "-sign", work / "sign.key",
                    input=message, stdout=subprocess.PIPE).stdout
    return b".".join((message, encode(signature))).decode()


def initialize(work, args, primary, dependency):
    primary.command("createdb", "psi")
    dependency.command("createdb", "account")
    dependency.command("createdb", "finance")
    migrate_env = dict(ENV, DATABASE_URL=dsn(primary.work, "psi"))
    run(args.psi_bin / "psi-migrate", env=migrate_env, stdout=subprocess.DEVNULL)
    primary.sql("psi", "CREATE ROLE drill_api LOGIN; CREATE ROLE drill_worker LOGIN")
    grants = work / "roles.json"
    grants.write_text(json.dumps({"api": "drill_api", "worker": "drill_worker"}))
    run(args.psi_bin / "psi-migrate", "configure-roles", grants, env=migrate_env,
        stdout=subprocess.DEVNULL)

    dependency.sql("account", "CREATE ROLE psi_account_runtime; CREATE ROLE psi_account_cleanup; "
                             "CREATE ROLE psi_account_delivery")
    migrations = ROOT / "account-server/migrations"
    for file in sorted(migrations.glob("V*__*.sql")):
        dependency.command("psql", "-Xq", "-v", "ON_ERROR_STOP=1", "-d", "account", "-f", file,
                           stdout=subprocess.DEVNULL)
    subject, session, grant, org, member, warehouse, hidden, supplier, sku = (
        str(uuid4()) for _ in range(9)
    )

    # All identifiers and values in this SQL are created by the disposable fixture.
    dependency.sql("account", f"""
        INSERT INTO account(id,login_name,login_key,status,activated_at)
        VALUES('{subject}','buyer','buyer','active',now());
        INSERT INTO oauth_client(client_id,name,kind) VALUES('stock','Stock','public');
        INSERT INTO client_audience(client_id,audience) VALUES('stock','psi-api');
        INSERT INTO login_session(id,account_id,cookie_digest,authenticated_at,expires_at)
        VALUES('{session}','{subject}',decode(repeat('a1',32),'hex'),now(),now()+interval '1 hour');
        INSERT INTO oauth_grant(id,session_id,client_id,audience,scopes)
        VALUES('{grant}','{session}','stock','psi-api',ARRAY['openid']);
    """)
    primary.sql("psi", f"""
        INSERT INTO organization(id,name) VALUES('{org}','Failover Drill');
        INSERT INTO member(org_id,id,issuer,subject) VALUES('{org}','{member}','{ISSUER}','{subject}');
        INSERT INTO member_role VALUES
            ('{org}','{member}','purchaser'),('{org}','{member}','warehouse_operator');
        INSERT INTO warehouse(org_id,id,code,name,timezone,kind) VALUES
            ('{org}','{warehouse}','A','Receiving','Asia/Shanghai','saleable'),
            ('{org}','{hidden}','B','Restricted','Asia/Shanghai','saleable');
        INSERT INTO warehouse_grant VALUES('{org}','{member}','{warehouse}');
        INSERT INTO partner(org_id,id,code,name,is_supplier)
        VALUES('{org}','{supplier}','SUP','Supplier',true);
        INSERT INTO sku(org_id,id,code,name,specification,base_unit,qty_scale,tracking_mode,
            expiry_required,shelf_life_rule,rule_version,min_receipt_days,min_ship_days,warning_days)
        VALUES('{org}','{sku}','ITEM','Drill item','Base','EA',0,'quantity',false,'{{}}',1,0,0,0);
        INSERT INTO sku_unit VALUES('{org}','{sku}','EA','fixed',1);
    """)
    return SimpleNamespace(subject=subject, session=session, grant=grant, org=org, warehouse=warehouse,
                           hidden=hidden, supplier=supplier, sku=sku)


def lost_reply(client, receipt, primary, org, timeout):
    target = urlsplit(client.base)
    connection = HTTPConnection(target.hostname, target.port, timeout=timeout)
    try:
        connection.request("POST", f"{target.path}/receipts/{receipt}/post",
                           json.dumps({"expected_version": 1}),
                           headers=dict(client.headers, **{"Idempotency-Key": "post-disconnected",
                                                          "Content-Type": "application/json"}))
        stored = await_value(
            lambda: primary.sql("psi", "SELECT response_body FROM command_result "
                                f"WHERE org_id='{org}' AND idem_key='post-disconnected' AND response_status=200"),
            bool, timeout=timeout, label="receipt response never committed")
        # Close the client connection with the response unread.
        return json.loads(stored)
    finally:
        connection.close()


def drill(args, work):
    with ExitStack() as stack:
        primary = Postgres(stack, args.pg_bin, work / "primary", args.timeout)
        standby = Postgres(stack, args.pg_bin, work / "standby", args.timeout)
        dependency = Postgres(stack, args.pg_bin, work / "dependencies", args.timeout)
        for node in (primary, dependency):
            node.init()
            node.start()
        seed = initialize(work, args, primary, dependency)
        standby.follow(primary)
        standby.start()
        check(standby.sql("psi", "SELECT pg_is_in_recovery()") == "t", "expected a streaming standby")
        endpoint = work / "database"
        endpoint.symlink_to(primary.work, target_is_directory=True)

        tls_fixture(work)
        ports = free_ports(11)
        account_http, account_grpc, account_mcp = ports[:3]
        api_a, api_b, grpc_a, grpc_b, worker_a, worker_b, finance_http, finance_grpc = ports[3:]
        account_url = f"https://{listen(account_grpc)}"
        ca = str(work / "ca.crt")
        settings = dict(
            ACCOUNT_ISSUER=ISSUER, ACCOUNT_BIND=listen(account_http),
            ACCOUNT_GRPC_BIND=listen(account_grpc), ACCOUNT_MCP_BIND=listen(account_mcp),
            ACCOUNT_DATABASE_URL=dsn(dependency.work, "account"),
            ACCOUNT_HMAC_KEY=secrets.token_hex(32), ACCOUNT_PROXY_TOKEN=secrets.token_hex(32),
            ACCOUNT_MTLS_CA=ca, ACCOUNT_MTLS_CERT=str(work / "server.crt"),
            ACCOUNT_MTLS_KEY=str(work / "server.key"), ACCOUNT_PUBLIC_KEY=str(work / "sign.pub"),
            ACCOUNT_SIGNING_KEY=str(work / "sign.key"),
        )
        account = start_service(stack, args.account_bin, settings, work, "account")
        jwks = f"http://{listen(account_http)}/jwks"
        await_value(lambda: http_status(jwks), lambda v: v == 200 or account.poll() is not None,
                    timeout=args.timeout, label="account not ready")
        check(account.poll() is None, "account exited during startup")
        with urlopen(jwks, timeout=5) as response:
            kid = json.load(response)["keys"][0]["kid"]
        jwt = token(work, kid, seed.subject, seed.session, seed.grant)

        psi = dict(ACCOUNT_ISSUER=ISSUER, ACCOUNT_GRPC_URL=account_url, ACCOUNT_CA_FILE=ca,
                   PSI_CERT_FILE=str(work / "psi.crt"), PSI_KEY_FILE=str(work / "psi.key"),
                   PSI_CURSOR_KEY_FILE=str(work / "cursor.key"), FINANCE_CA_FILE=ca,
                   PSI_FINANCE_ORGS=seed.org, PSI_GRPC_CERT_FILE=str(work / "server.crt"),
                   PSI_GRPC_KEY_FILE=str(work / "server.key"))
        apis, ready_urls, clients = [], [], []
        for name, http, grpc in (("api-a", api_a, grpc_a), ("api-b", api_b, grpc_b)):
            settings = dict(psi, PSI_HTTP_ADDR=listen(http), PSI_GRPC_ADDR=listen(grpc),
                            DATABASE_URL=dsn(endpoint, "psi", "drill_api"))
            apis.append(start_service(stack, args.psi_bin / "psi-api", settings, work, name))
            base = f"http://{listen(http)}"
            ready_urls.append(f"{base}/health/ready")
            clients.append(Client(f"{base}/api/v1", seed.org, jwt))

        settings = dict(psi, DATABASE_URL=dsn(endpoint, "psi", "drill_worker"),
                        FINANCE_GRPC_URL=f"https://{listen(finance_grpc)}")
        workers = [start_service(stack, args.psi_bin / "psi-worker",
                                 dict(settings, PSI_METRICS_ADDR=listen(port)), work, name)
                   for name, port in (("worker-a", worker_a), ("worker-b", worker_b))]
        worker_urls = [f"http://{listen(port)}/metrics" for port in (worker_a, worker_b)]
        run_settings = dict(FINANCE_DATABASE_URL=dsn(dependency.work, "finance"), FINANCE_MODE="standard",
                            FINANCE_ACCOUNT_URL=account_url, FINANCE_PSI_URL=f"https://{listen(grpc_a)}",
                            FINANCE_PSI_ORGS=seed.org, FINANCE_CURSOR_KEY=secrets.token_hex(32),
                            FINANCE_HTTP_ADDR=listen(finance_http), FINANCE_GRPC_ADDR=listen(finance_grpc),
                            FINANCE_WORKLOAD_CA=ca, FINANCE_WORKLOAD_CERT=str(work / "finance.crt"),
                            FINANCE_WORKLOAD_KEY=str(work / "finance.key"))
        run(args.finance_bin, "migrate", env=dict(ENV, **run_settings), stdout=subprocess.DEVNULL)

        with ThreadPoolExecutor(2) as pool:
            def probe(urls, expected):
                def wait_for(url):
                    return await_value(lambda: http_status(url), lambda v: v == expected,
                                       timeout=args.timeout, label=f"expected {expected} from {url}")

                return list(pool.map(wait_for, urls))

            probe(ready_urls, 204)
            # The finance listener stays down until promotion so delivery must continue on the new primary.
            probe(worker_urls, 200)
            day = datetime.now(ZoneInfo("Asia/Shanghai")).date().isoformat()
            first, second = clients
            stock = dict(warehouse_id=seed.warehouse, sku_id=seed.sku, unit_code="EA")
            ordered = "4" if args.disconnect_standby_before_last_post else "3"
            order = place_order(first, "purchase-orders", seed.supplier, day, stock, ordered, "1.23")
            source, = order["lines"]

            def draft(client, key):
                body = {"business_date": day, "lines": [{
                    "warehouse_id": seed.warehouse, "sku_id": seed.sku,
                    "purchase_line_id": source["line_id"], "base_qty": "1",
                }]}
                return client.request("receipts", body, status=201, key=key)["id"]

            receipt_a = draft(first, "draft-a")
            receipt_b = draft(second, "draft-b")
            receipt_c = draft(first, "draft-c")
            isolated_receipt = (draft(first, "draft-isolated")
                                if args.disconnect_standby_before_last_post else None)

            def post(client, receipt, key):
                return client.request(f"receipts/{receipt}/post", {"expected_version": 1}, key=key)

            acknowledged = post(first, receipt_a, "post-acknowledged")
            committed = lost_reply(second, receipt_b, primary, seed.org, args.timeout)
            prior_postings = [value["posting_id"] for value in (acknowledged, committed)]
            replayed_lsn = primary.sql("psi", "SELECT pg_current_wal_flush_lsn()")
            await_value(lambda: standby.sql("psi", f"SELECT pg_last_wal_replay_lsn()>='{replayed_lsn}'::pg_lsn"),
                        lambda v: v == "t", timeout=args.timeout, label="standby lagged behind cutoff")
            if isolated_receipt:
                standby.stop()
                isolated_posting = post(first, isolated_receipt, "post-without-replication")["posting_id"]
                prior_postings.append(isolated_posting)
            lsn = primary.sql("psi", "SELECT pg_current_wal_flush_lsn()")

            started = time.monotonic()
            primary.stop("immediate")
            check(not primary.responds(), "old primary still accepts connections")
            unavailable = probe(ready_urls, 503)
            if isolated_receipt:
                standby.start()
            standby.promote()
            check(standby.sql("psi", "SELECT pg_is_in_recovery()") == "f", "promotion did not finish")
            replacement = work / "database-new"
            replacement.symlink_to(standby.work, target_is_directory=True)
            os.replace(replacement, endpoint)
            available = probe(ready_urls, 204)
            reconnect_seconds = round(time.monotonic() - started, 3)
            probe(worker_urls, 200)

            surviving = standby.sql("psi", f"SELECT count(*) FROM posting WHERE org_id='{seed.org}' "
                                    "AND id IN (" + ",".join(f"'{posting}'" for posting in prior_postings) + ")")
            lost_postings = len(prior_postings) - int(surviving)
            cutover = dict(api_processes=[p.pid for p in apis], worker_processes=[p.pid for p in workers],
                           unavailable_status=unavailable, available_status=available,
                           confirmed_replay_lsn=replayed_lsn, last_primary_flush_lsn=lsn,
                           missing_pre_cutover_postings=lost_postings,
                           reconnect_seconds=reconnect_seconds, old_primary_stopped=True)
            if isolated_receipt:
                check(lost_postings == 1, "expected exactly one unreplicated posting")
                check(standby.sql("psi", f"SELECT status FROM stock_doc WHERE org_id='{seed.org}' "
                                         f"AND id='{isolated_receipt}'") == "draft",
                      "the intentionally unreplicated receipt should still be draft")
                check(standby.sql("psi", f"SELECT count(*) FROM posting WHERE org_id='{seed.org}' "
                                         f"AND id='{isolated_posting}'") == "0",
                      "the intentionally unreplicated posting unexpectedly survived")
                gap = standby.sql("psi", f"SELECT pg_wal_lsn_diff('{lsn}', '{replayed_lsn}')")
                check(int(gap) > 0, "no WAL gap recorded for the lost posting")
                return dict(**cutover, safe_to_resume_writes=False, wal_gap_bytes=int(gap),
                            receipt_requiring_review=isolated_receipt, missing_posting_id=isolated_posting)
            check(lost_postings == 0, "confirmed pre-cutover posting missing from promoted standby")
            check(post(first, receipt_b, "post-disconnected") == committed,
                  "retry did not return the original response")
            check(post(second, receipt_a, "post-acknowledged") == acknowledged,
                  "acknowledged posting changed after promotion")
            duplicates = [pool.submit(post, client, receipt_c, "post-after-promotion") for client in clients]
            after, replay = [job.result() for job in duplicates]
            check(after == replay, "concurrent posting on live APIs returned different results")
            for client in clients:
                client.request(f"warehouses/{seed.hidden}", status=404)
        finance = start_service(stack, args.finance_bin, run_settings, work, "finance")
        postings = [*prior_postings, after["posting_id"]]

        def all_booked():
            return standby.sql("psi", f"SELECT count(*) FROM trade_posting WHERE org_id='{seed.org}' "
                               "AND finance_status='booked'")

        await_value(all_booked, lambda v: int(v) == len(postings), timeout=args.timeout,
                    label="finance inbox did not book all postings")
        check(all(process.poll() is None for process in [*apis, *workers, finance]),
              "a service exited during the cutover")
        check(not primary.responds(), "old primary accepted traffic after cutover")
        check(standby.sql("psi", f"SELECT count(*) FROM posting WHERE org_id='{seed.org}'") == "3",
              "unexpected number of successful postings")
        check(standby.sql("psi", f"SELECT count(*) FROM stock_entry WHERE org_id='{seed.org}'") == "3",
              "duplicate or missing inventory entries")
        check(standby.sql("psi", f"SELECT sum(on_hand)::int FROM stock_balance WHERE org_id='{seed.org}'") == "3",
              "final stock quantity differs from the three receipt postings")
        evidence = verify_accounting(
            work, SimpleNamespace(org=seed.org, finance_bin=args.finance_bin,
                                  finance_mode="standard", required_posting=postings),
            standby.database("psi"), dependency.database("finance"),
        )
        check(balances_match(evidence) and evidence["trade_lines"] == 3, f"reconciliation failed: {evidence}")
        return dict(**cutover, safe_to_resume_writes=True, same_idempotent_receipts=True, **evidence)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pg-bin", required=True, type=Path, help="PostgreSQL 16 client and server binaries")
    parser.add_argument("--psi-bin", type=Path, default=ROOT / "psi-server/target/debug")
    parser.add_argument("--account-bin", type=Path, default=ROOT / "account-server/target/debug/account-api")
    parser.add_argument("--finance-bin", type=Path, default=ROOT / "finance-server/target/debug/finance-server")
    parser.add_argument("--timeout", type=int, default=40, help="Maximum seconds per readiness or database step")
    parser.add_argument("--disconnect-standby-before-last-post", action="store_true",
                        help="Simulate loss of one confirmed posting and report the receipt to reconcile")
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    for name in ("pg_bin", "psi_bin", "account_bin", "finance_bin"):
        setattr(args, name, getattr(args, name).resolve())
    with tempfile.TemporaryDirectory(prefix="psi-ha-", dir="/tmp") as directory:
        work = Path(directory)
        try:
            pg_ctl = args.pg_bin / "pg_ctl"
            version = run(pg_ctl, "--version", stdout=subprocess.PIPE, text=True).stdout
            check("(PostgreSQL) 16." in version, "a PostgreSQL 16 installation is required")
            evidence = drill(args, work)
        except (OSError, ValueError, RuntimeError, AssertionError, subprocess.SubprocessError) as error:
            print(f"failover drill failed: {error}", file=sys.stderr)
            for log in sorted(work.rglob("*.log")):
                tail = log.read_text(errors="replace").splitlines()[-10:]
                if tail:
                    print(f"{log.relative_to(work)}\n" + "\n".join(tail), file=sys.stderr)
            return 1
    print(json.dumps(evidence, ensure_ascii=False, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
