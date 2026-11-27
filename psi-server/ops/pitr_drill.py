"""Restore independent PostgreSQL 16 physical backups to a shared time and reconcile PSI and finance."""

import argparse
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from uuid import UUID

from restore_drill import Database, balances_match, verify_accounting


@dataclass(frozen=True)
class Source:
    backup: Path
    wal: Path
    database: str
    user: str
    timeline: str


def timestamp(value):
    # PostgreSQL renders fractional seconds without trailing zeros. strptime accepts one to six digits.
    format_string = "%Y-%m-%dT%H:%M:%S.%f%z" if "." in value else "%Y-%m-%dT%H:%M:%S%z"
    try:
        return datetime.strptime(value, format_string).astimezone(timezone.utc)
    except ValueError as error:
        raise argparse.ArgumentTypeError("expected an RFC 3339 timestamp with an offset") from error


def binary(directory, name):
    return str(directory / name) if directory else name


def clean_environment():
    return {key: value for key, value in os.environ.items() if not key.startswith("PG")}


def verify_base(source, pg_bin, env):
    if not (source.backup / "backup_label").is_file() or not source.wal.is_dir():
        raise ValueError("expected a plain pg_basebackup directory and an archived WAL directory")
    if (source.backup / "PG_VERSION").read_text().strip() != "16":
        raise ValueError("the physical drill requires a PostgreSQL 16 base backup")
    # Plain backups created with user tablespaces or a separate WAL volume contain external links.
    if any(path.is_symlink() for path in source.backup.rglob("*")):
        raise ValueError("restore requires a self-contained base backup without symbolic links")
    with (source.backup / "backup_manifest").open() as manifest_file:
        manifest = json.load(manifest_file)
    files = manifest.get("Files") if isinstance(manifest, dict) else None
    if not isinstance(files, list) or not files or any(
        not isinstance(item, dict) or not item.get("Checksum") for item in files
    ):
        raise ValueError("the base backup manifest must include file checksums")
    subprocess.run([binary(pg_bin, "pg_verifybackup"), "-e", "-q", str(source.backup)],
                   env=env, check=True)


def write_configs(work, data, target, timeline):
    # PGDATA was copied into a private directory. Do not load copied server settings or replication config.
    for name in ("postgresql.auto.conf", "standby.signal", "postmaster.pid", "postmaster.opts"):
        (data / name).unlink(missing_ok=True)
    (data / "recovery.signal").touch()
    (work / "pg_hba.conf").write_text("local all all trust\n")
    conf = {
        "hba_file": str(work / "pg_hba.conf"),
        "ident_file": str(work / "pg_ident.conf"),
        "listen_addresses": "",
        "unix_socket_directories": str(work),
        "unix_socket_permissions": "0700",
        "port": "5432",
        "hot_standby": "off",
        "archive_mode": "off",
        "autovacuum": "off",
        "default_transaction_read_only": "on",
        "max_logical_replication_workers": "0",
        "restore_command": '/bin/cp "$PSI_PITR_WAL_DIR/%f" "%p"',
        "recovery_target_time": target.isoformat(timespec="microseconds"),
        "recovery_target_inclusive": "on",
        "recovery_target_timeline": timeline,
        "recovery_target_action": "promote",
    }
    (work / "pg_ident.conf").touch()
    config = work / "pitr.conf"
    config.write_text("".join(key + " = '" + value.replace("'", "''") + "'\n" for key, value in conf.items()))
    return config


@contextmanager
def recover(work, source, a):
    work.mkdir(mode=0o700)
    env = clean_environment()
    env.update(PGHOST=str(work), PGUSER=source.user, PGPORT="5432", PGCLIENTENCODING="UTF8",
               PGOPTIONS="-c session_preload_libraries= -c local_preload_libraries= -c timezone=UTC -c default_transaction_read_only=on",
               PSI_PITR_WAL_DIR=str(source.wal.resolve()))
    verify_base(source, a.pg_bin, env)
    data = work / "data"
    shutil.copytree(source.backup, data, symlinks=True)
    data.chmod(0o700)
    config = write_configs(work, data, a.target, source.timeline)

    def run(name, *args, **kwargs):
        timeout = kwargs.pop("timeout", a.timeout)
        return subprocess.run([binary(a.pg_bin, name), *args], env=env, check=True, timeout=timeout, **kwargs)

    log_path = work / "postgres.log"
    with log_path.open("w") as log:
        server = subprocess.Popen([binary(a.pg_bin, "postgres"), "-D", data, "-c", f"config_file={config}"],
                                  stdout=log, stderr=log, env=env)
        try:
            ready = [binary(a.pg_bin, "pg_isready"), "-q", "-d", source.database, "-t", "1"]
            deadline = time.monotonic() + a.timeout
            while True:
                if server.poll() is not None or time.monotonic() >= deadline:
                    reasons = log_path.read_text(errors="replace").splitlines()[-12:]
                    raise RuntimeError(f"{source.database} failed to reach the recovery target\n" + "\n".join(reasons))
                if subprocess.run(ready, env=env, timeout=3).returncode == 0:
                    break
                time.sleep(0.1)
            proof = json.loads(run(
                "psql", "-X", "-At", "-v", "ON_ERROR_STOP=1", "-d", source.database, "-c",
                """SELECT jsonb_build_object(
                    'in_recovery', pg_is_in_recovery(),
                    'wal_replay_lsn', pg_last_wal_replay_lsn(),
                    'last_replayed_transaction_at', pg_last_xact_replay_timestamp(),
                    'system_identifier', (pg_control_system()).system_identifier::text,
                    'timeline_after_promotion', (pg_control_checkpoint()).timeline_id)""",
                stdout=subprocess.PIPE,
            ).stdout)
            if proof["in_recovery"] or proof["wal_replay_lsn"] is None:
                raise RuntimeError(f"{source.database} is missing replay evidence")
            if proof["last_replayed_transaction_at"] and timestamp(proof["last_replayed_transaction_at"]) > a.target:
                raise RuntimeError(f"{source.database} replayed beyond the requested time")
            yield Database(source.database, run, env), proof
        finally:
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(timeout=30)
                except subprocess.TimeoutExpired:
                    # SIGQUIT asks PostgreSQL to terminate its child processes immediately.
                    server.send_signal(signal.SIGQUIT)
                    server.wait(timeout=10)


def drill(work, a):
    started = time.monotonic()
    with ExitStack() as stack:
        sources = [
            Source(a.psi_base, a.psi_wal, a.psi_db, a.psi_user, a.psi_timeline),
            Source(a.finance_base, a.finance_wal, a.finance_db, a.finance_user, a.finance_timeline),
        ]
        recovered = [stack.enter_context(recover(work / name, source, a))
                     for name, source in zip(("psi", "finance"), sources)]
        restored = time.monotonic()
        (psi, psi_proof), (finance, finance_proof) = recovered
        result = verify_accounting(work, a, psi, finance)
    result.update(
        target=a.target.isoformat(),
        physical_restore_seconds=round(restored - started, 3),
        drill_seconds=round(time.monotonic() - started, 3),
        recovery={"psi": psi_proof, "finance": finance_proof},
    )
    if a.incident_time is not None:
        result["incident_to_target_seconds"] = (a.incident_time - a.target).total_seconds()
    return result


def timeline(value):
    if value in {"latest", "current"} or (value.isascii() and value.isdigit() and 0 < int(value) < 2**32):
        return value
    raise argparse.ArgumentTypeError("expected current, latest or a numeric WAL timeline")


def database_name(value):
    # libpq accepts a connection string in place of a database name. Keep the target on our socket.
    if not value or "=" in value or value.startswith(("postgres://", "postgresql://")):
        raise argparse.ArgumentTypeError("expected a database name, not a connection string")
    return value


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for domain in ("psi", "finance"):
        p.add_argument(f"--{domain}-base", required=True, type=Path)
        p.add_argument(f"--{domain}-wal", required=True, type=Path)
        p.add_argument(f"--{domain}-db", required=True, type=database_name)
        p.add_argument(f"--{domain}-user", default="postgres", help="Superuser present in the physical backup")
        p.add_argument(f"--{domain}-timeline", type=timeline, default="latest")
    p.add_argument("--target", type=timestamp, required=True)
    p.add_argument("--incident-time", type=timestamp)
    p.add_argument("--org", type=UUID, required=True)
    p.add_argument("--required-posting", type=UUID, action="append", default=[],
                   help="A posting that must be booked on both sides at the restored cutoff. Repeat as needed.")
    p.add_argument("--pg-bin", type=Path)
    p.add_argument("--finance-bin", default=shutil.which("finance-server") or "finance-server")
    p.add_argument("--finance-mode", choices=("standard", "simulation"), default="standard")
    p.add_argument("--timeout", type=int, default=120, help="Maximum seconds to wait for each restore to reach its target")
    a = p.parse_args()
    if a.timeout <= 0 or (a.incident_time is not None and a.incident_time < a.target):
        p.error("expected positive timeout and incident time on or after target")
    if a.psi_base.resolve() == a.finance_base.resolve() or a.psi_wal.resolve() == a.finance_wal.resolve():
        p.error("supply separate base backups and WAL directories for PSI and finance")
    try:
        # Keep socket names below the operating system limit.
        with tempfile.TemporaryDirectory(prefix="psi-pitr-", dir="/tmp") as directory:
            result = drill(Path(directory), a)
    except (argparse.ArgumentTypeError, ValueError, OSError, RuntimeError, subprocess.SubprocessError) as error:
        print(str(error), file=sys.stderr)
        raise SystemExit(2) from error
    print(json.dumps(result, ensure_ascii=False))
    if not balances_match(result):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
