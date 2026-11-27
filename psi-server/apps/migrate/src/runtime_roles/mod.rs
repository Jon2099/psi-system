use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::{collections::HashSet, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Roles {
    api: String,
    worker: String,
    operations: Option<String>,
    monitor: Option<String>,
}

pub async fn configure(db: &mut PgConnection, path: &Path) -> Result<Value> {
    let roles: Roles = serde_json::from_slice(&std::fs::read(path)?)?;
    let grants = [
        (Some(roles.api.as_str()), include_str!("api.sql"), false),
        (
            Some(roles.worker.as_str()),
            include_str!("worker.sql"),
            false,
        ),
        (
            roles.operations.as_deref(),
            include_str!("operations.sql"),
            false,
        ),
        (roles.monitor.as_deref(), include_str!("monitor.sql"), true),
    ];
    let mut names = HashSet::new();
    let mut tx = db.begin().await?;
    sqlx::raw_sql("SET LOCAL search_path=pg_catalog,public; SET LOCAL lock_timeout='5s';")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('psi_runtime_privileges',0))")
        .execute(&mut *tx)
        .await?;
    let owns_schema: bool = sqlx::query_scalar(
        "SELECT
        has_database_privilege(current_database(),'CONNECT WITH GRANT OPTION')
        AND has_schema_privilege('public','USAGE WITH GRANT OPTION')
        AND has_schema_privilege('psi_archive','USAGE WITH GRANT OPTION')
        AND NOT EXISTS (SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname IN ('public','psi_archive') AND c.relkind IN ('r','p','v','m','f')
                AND NOT pg_has_role(c.relowner,'USAGE'))",
    )
    .fetch_one(&mut *tx)
    .await?;
    ensure!(
        owns_schema,
        "use the PSI migration owner to configure database roles"
    );
    let public_access: bool = sqlx::query_scalar(
        "SELECT EXISTS(
        SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        WHERE n.nspname IN ('public','psi_archive') AND (
            EXISTS(SELECT FROM aclexplode(c.relacl) p WHERE p.grantee=0)
            OR EXISTS(SELECT FROM pg_attribute a CROSS JOIN LATERAL aclexplode(a.attacl) p
                WHERE a.attrelid=c.oid AND p.grantee=0)))",
    )
    .fetch_one(&mut *tx)
    .await?;
    ensure!(
        !public_access,
        "revoke PUBLIC access to PSI relations before configuring dedicated roles"
    );
    let database: String = sqlx::query_scalar("SELECT quote_ident(current_database())")
        .fetch_one(&mut *tx)
        .await?;
    for (name, sql, monitor) in grants {
        let Some(name) = name else { continue };
        ensure!(names.insert(name), "runtime role names must be distinct");
        let role:Option<String>=sqlx::query_scalar("SELECT r.rolname::text FROM pg_roles r
            WHERE r.rolname=$1 AND r.rolcanlogin AND NOT r.rolsuper AND NOT r.rolcreaterole AND NOT r.rolcreatedb
              AND NOT r.rolreplication AND NOT r.rolbypassrls AND r.rolname<>current_user
              AND NOT has_database_privilege(r.oid,current_database(),'CREATE')
              AND NOT has_schema_privilege(r.oid,'public','CREATE')
              AND NOT has_schema_privilege(r.oid,'psi_archive','CREATE')
              AND NOT EXISTS(SELECT FROM pg_auth_members membership JOIN pg_roles parent ON parent.oid=membership.roleid
                WHERE membership.member=r.oid AND NOT ($2 AND parent.rolname='pg_read_all_stats' AND NOT membership.admin_option))
              AND NOT EXISTS(SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
                WHERE n.nspname IN ('public','psi_archive') AND c.relowner=r.oid)
              AND NOT EXISTS(SELECT FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
                WHERE n.nspname IN ('public','psi_archive') AND p.proowner=r.oid)
              AND NOT EXISTS(SELECT FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
                WHERE n.nspname IN ('public','psi_archive') AND t.typowner=r.oid)")
            .bind(name).bind(monitor).fetch_optional(&mut *tx).await?;
        let role = role.with_context(|| {
            format!("role {name:?} is missing or has ownership, memberships or elevated privileges")
        })?;
        let identifier = format!("\"{}\"", role.replace('"', "\"\""));
        sqlx::raw_sql(&format!(
            "REVOKE ALL PRIVILEGES ON ALL TABLES IN SCHEMA public,psi_archive FROM {identifier};
            GRANT CONNECT ON DATABASE {database} TO {identifier};"
        ))
        .execute(&mut *tx)
        .await?;
        sqlx::raw_sql(&sql.replace("__ROLE__", &identifier))
            .execute(&mut *tx)
            .await?;
        let unexpected_grant: bool = sqlx::query_scalar(
            "SELECT EXISTS (
            SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            CROSS JOIN LATERAL (
                SELECT grantor,grantee,is_grantable FROM aclexplode(c.relacl)
                UNION ALL
                SELECT p.grantor,p.grantee,p.is_grantable FROM pg_attribute a
                    CROSS JOIN LATERAL aclexplode(a.attacl) p WHERE a.attrelid=c.oid
            ) acl
            WHERE n.nspname IN ('public','psi_archive') AND acl.grantee=$1::regrole
                AND (acl.grantor<>c.relowner OR acl.is_grantable))",
        )
        .bind(&identifier)
        .fetch_one(&mut *tx)
        .await?;
        ensure!(
            !unexpected_grant,
            "role {name:?} retains relation grants from another grantor or grant options"
        );
    }
    tx.commit().await?;
    Ok(
        json!({"api":roles.api,"worker":roles.worker,"operations":roles.operations,"monitor":roles.monitor}),
    )
}
