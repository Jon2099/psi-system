"""Exercise the PSI database role grants in an isolated PostgreSQL 16 cluster."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile
from urllib.parse import quote
from uuid import uuid4

from restore_drill import cluster

ROLES = {kind: "fixture_" + kind for kind in ("api", "worker", "operations", "monitor")}
OWNER = "fixture_migration_owner"
DB = "psi_business"


def verify(work, args):
    with cluster(work, args.pg_bin) as (run, env):
        def sql(database, statement, user=None):
            flags = ["-X", "-Atq", "-v", "ON_ERROR_STOP=1", "-d", database]
            if user:
                flags += ["-U", user]
            return run("psql", *flags, input=statement, text=True, capture_output=True).stdout.strip()

        for role in (OWNER, *ROLES.values()):
            sql("postgres", f"CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE")
        sql("postgres", "GRANT pg_read_all_stats TO " + ROLES["monitor"])
        run("createdb", "--owner", OWNER, DB)
        migration = dict(env, DATABASE_URL=f"postgres://{OWNER}@localhost/{DB}?host={quote(str(work), safe='')}")
        subprocess.run([args.migrate_bin], env=migration, check=True)
        config = work / "roles.json"

        def configure(roles):
            config.write_text(json.dumps(roles))
            return subprocess.run([args.migrate_bin, "configure-roles", config],
                                  env=migration, text=True, capture_output=True)

        for _ in range(2):
            configured = configure(ROLES)
            assert configured.returncode == 0, configured.stderr
            assert json.loads(configured.stdout) == ROLES
        assert configure(dict(ROLES, operations=ROLES["api"])).returncode != 0
        assert configure(dict(ROLES, monitor=OWNER)).returncode != 0

        org, record = uuid4(), uuid4()
        sql(DB, f"INSERT INTO organization(id,name) VALUES('{org}','ACL fixture')", OWNER)
        sql(DB, f"""INSERT INTO audit_event(org_id,id,actor_ref,action,resource_type,resource_id,request_id,occurred_at)
            VALUES('{org}','{record}','fixture','post','stock_doc','{org}','acl-drill',now())""", ROLES["api"])
        assert sql(DB, f"""SELECT count(*) FROM
            (SELECT id FROM organization WHERE id='{org}' FOR UPDATE) locked""", ROLES["api"]) == "1"

        def denied(kind, statement, reason="permission denied"):
            try:
                sql(DB, statement, ROLES[kind])
            except subprocess.CalledProcessError as error:
                assert reason in error.stderr, error.stderr
            else:
                raise AssertionError(f"{kind} unexpectedly executed: {statement}")

        for kind in ROLES:
            denied(kind, "UPDATE audit_event SET reason='overwritten'")
            denied(kind, "TRUNCATE audit_event")
            denied(kind, "DELETE FROM stock_entry")
            denied(kind, "ALTER TABLE audit_event DISABLE TRIGGER ALL", "must be owner")
            denied(kind, "CREATE TABLE public.illicit (id integer)")
        denied("api", f"UPDATE organization SET id='{uuid4()}' WHERE id='{org}'", "append-only")
        denied("api", "UPDATE outbox SET payload='{}'")
        denied("api", "SELECT reason FROM audit_event")
        denied("worker", "UPDATE stock_balance SET on_hand=100")
        denied("worker", "INSERT INTO stock_entry DEFAULT VALUES")
        denied("operations", "UPDATE outbox SET payload='{}'")
        denied("monitor", "SELECT payload FROM outbox")
        assert sql(DB, f"SELECT count(*) FROM audit_event WHERE id='{record}'", OWNER) == "1"
        return {"migration_owner_is_superuser": False, "runtime_roles": list(ROLES), "protected_audit_rows": 1}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pg-bin", type=Path)
    parser.add_argument("--migrate-bin", type=Path, required=True)
    with tempfile.TemporaryDirectory(prefix="psi-acl-", dir="/tmp") as directory:
        print(json.dumps(verify(Path(directory), parser.parse_args())))


if __name__ == "__main__":
    main()
