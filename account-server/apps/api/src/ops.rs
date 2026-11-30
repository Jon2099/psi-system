use crate::{Failure, admin, client, hmac_key, issuer, pool, resources};
use account_identity::{hash_password, login_name, password_allowed, random_token};
use account_storage::{Audit, account, revoke_sessions};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::json;
use std::{
    env,
    io::{self, IsTerminal, Write},
};
use uuid::Uuid;

fn operation_error(error: Failure) -> anyhow::Error {
    anyhow!("{}", error.1)
}

fn read_password() -> Result<String> {
    if io::stdin().is_terminal() {
        let first = rpassword::prompt_password("First administrator password: ")?;
        ensure!(
            first == rpassword::prompt_password("Confirm password: ")?,
            "passwords do not match"
        );
        return Ok(first);
    }
    let mut password = String::new();
    io::stdin().read_line(&mut password)?;
    Ok(password.trim_end_matches(['\r', '\n']).into())
}

// A revoked administrator still counts as initialized. Serialize the final check with
// the interactive bootstrap command, and keep password hashing outside the transaction.
async fn bootstrap_admin(
    db: &sqlx::PgPool,
    login: &str,
    password: impl FnOnce() -> Result<String>,
) -> Result<Option<Uuid>> {
    let check = "select exists(select 1 from account_admin)";
    if sqlx::query_scalar::<_, bool>(check).fetch_one(db).await? {
        return Ok(None);
    }
    ensure!(login_name(login).is_some(), "invalid login name");
    let password = password()?;
    ensure!(
        password_allowed(&password) && !crate::compromised_passwords()?.contains(&password),
        "password rejected by policy"
    );
    let hash = hash_password(&password)?;
    let mut tx = db.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(82751241)")
        .execute(&mut *tx)
        .await?;
    if sqlx::query_scalar::<_, bool>(check)
        .fetch_one(&mut *tx)
        .await?
    {
        return Ok(None);
    }
    let row = admin::insert(&mut tx, &hmac_key("ACCOUNT_NAME_HMAC_KEY")?, login)
        .await
        .map_err(operation_error)?;
    sqlx::query("insert into password_credential(account_id,password_hash) values($1,$2)")
        .bind(row.id)
        .bind(hash)
        .execute(&mut *tx)
        .await?;
    sqlx::query("update account set activated_at=clock_timestamp() where id=$1")
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("insert into account_admin(account_id) values($1)")
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
    Audit::new("account_create", None, Some(row.id))
        .insert(&mut tx)
        .await?;
    Audit::new("admin_grant", None, Some(row.id))
        .insert(&mut tx)
        .await?;
    tx.commit().await?;
    Ok(Some(row.id))
}

pub async fn run(command: &str, args: Vec<String>) -> Result<()> {
    if matches!(command, "maintain" | "maintain-loop") && args.is_empty() {
        let url = env::var("ACCOUNT_MAINTENANCE_DATABASE_URL")
            .context("ACCOUNT_MAINTENANCE_DATABASE_URL")?;
        return crate::maintenance::run(&pool(&url, 1).await?, command == "maintain-loop").await;
    }
    if command == "ensure-initial-admin" && args.is_empty() {
        let url = env::var("ACCOUNT_MAINTENANCE_DATABASE_URL")
            .context("ACCOUNT_MAINTENANCE_DATABASE_URL")?;
        let db = pool(&url, 1).await?;
        let created = bootstrap_admin(&db, "admin", || {
            env::var("ACCOUNT_INITIAL_ADMIN_PASSWORD").context("ACCOUNT_INITIAL_ADMIN_PASSWORD")
        })
        .await?;
        tracing::info!(created = created.is_some(), "initial administrator checked");
        return Ok(());
    }
    let [first, ..] = args.as_slice() else {
        bail!(
            "usage: account-api bootstrap-admin LOGIN | register-client ID REDIRECT AUDIENCE [LOGOUT] [--allow-refresh] | add-client-audience ID AUDIENCE | erase-login-name SUBJECT"
        );
    };
    let url =
        env::var("ACCOUNT_MAINTENANCE_DATABASE_URL").context("ACCOUNT_MAINTENANCE_DATABASE_URL")?;
    let db = pool(&url, 1).await?;
    match command {
        "bootstrap-admin" if args.len() == 1 => {
            let issuer = issuer()?;
            let id = bootstrap_admin(&db, first, read_password)
                .await?
                .context("administrator bootstrap has already run")?;
            println!("{}", json!({"issuer":issuer,"sub":id}));
        }
        "register-client" if (3..=5).contains(&args.len()) => {
            let id = first;
            let redirect = &args[1];
            let audience = &args[2];
            let (logout, allow_refresh) = match &args[3..] {
                [] => (None, false),
                [flag] if flag == "--allow-refresh" => (None, true),
                [logout] => (Some(logout), false),
                [logout, flag] if flag == "--allow-refresh" => (Some(logout), true),
                _ => bail!("expected [LOGOUT] [--allow-refresh]"),
            };
            ensure!(
                client::identifier(id) && !client::reserved_workload(id),
                "invalid client ID"
            );
            ensure!(
                resources(&issuer()?)?.values().any(|aud| aud == audience),
                "unknown resource audience"
            );
            let mut tx = db.begin().await?;
            let changed = sqlx::query("insert into oauth_client(client_id,name,kind,allow_refresh) values($1,$1,'public',$2)
                on conflict do nothing").bind(id).bind(allow_refresh).execute(&mut *tx).await?;
            ensure!(changed.rows_affected() == 1, "client already exists");
            client::set_uris(&mut tx, id, std::slice::from_ref(redirect), false)
                .await
                .map_err(operation_error)?;
            if let Some(logout) = logout {
                client::set_uris(&mut tx, id, std::slice::from_ref(logout), true)
                    .await
                    .map_err(operation_error)?;
            }
            sqlx::query("insert into client_audience(client_id,audience) values($1,$2)")
                .bind(id)
                .bind(audience)
                .execute(&mut *tx)
                .await?;
            let mut audit = Audit::new("client_config", None, None);
            audit.target = Some(("oauth_client", id));
            audit.detail = json!({"version":1,"kind":"public","operation":"register"});
            audit.insert(&mut tx).await?;
            tx.commit().await?;
            println!("{}", json!({"client_id":id,"audience":audience}));
        }
        "add-client-audience" if args.len() == 2 => {
            let audience = &args[1];
            ensure!(
                client::identifier(first)
                    && !client::reserved_workload(first)
                    && resources(&issuer()?)?
                        .values()
                        .any(|known| known == audience),
                "unknown client or resource audience"
            );
            let mut tx = db.begin().await?;
            let public: Option<String> = sqlx::query_scalar(
                "select kind from oauth_client where client_id=$1 and enabled for update",
            )
            .bind(first)
            .fetch_optional(&mut *tx)
            .await?;
            ensure!(
                public.as_deref() == Some("public"),
                "enabled public client required"
            );
            let inserted = sqlx::query("insert into client_audience(client_id,audience) values($1,$2) on conflict do nothing")
                .bind(first).bind(audience).execute(&mut *tx).await?;
            if inserted.rows_affected() == 1 {
                let mut audit = Audit::new("client_config", None, None);
                audit.target = Some(("oauth_client", first));
                audit.detail = json!({"version":1,"operation":"add_audience","audience":audience});
                audit.insert(&mut tx).await?;
            }
            tx.commit().await?;
        }
        "erase-login-name" if args.len() == 1 => {
            let sub: Uuid = first.parse()?;
            let mut tx = db.begin().await?;
            let row = account(&mut tx, sub, true)
                .await?
                .context("account not found")?;
            ensure!(
                row.status == "disabled",
                "disable the account before erasing its login name"
            );
            let name = format!("erased-{}", random_token().to_ascii_lowercase());
            admin::reserve_login(&mut tx, &hmac_key("ACCOUNT_NAME_HMAC_KEY")?, &name)
                .await
                .map_err(operation_error)?;
            sqlx::query(
                "update account set login_name=$2,login_key=$2,version=version+1 where id=$1",
            )
            .bind(sub)
            .bind(name)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "update admin_command set request_hash=null,response_status=410,response_body=$2
                where target_subject_id=$1 and response_body ? 'login_name'",
            )
            .bind(sub)
            .bind(json!({"code":"ACCOUNT_RESULT_ERASED"}))
            .execute(&mut *tx)
            .await?;
            let mut audit = Audit::new("account_rename", None, Some(sub));
            audit.detail = json!({"version":row.version+1,"operation":"erase"});
            audit.insert(&mut tx).await?;
            tx.commit().await?;
            println!("{}", json!({"sub":sub,"version":row.version+1}));
        }
        "grant-admin" | "revoke-admin" | "grant-account-operator" | "revoke-account-operator"
            if args.len() == 1 =>
        {
            let sub: Uuid = first.parse()?;
            let mut tx = db.begin().await?;
            let row = account(&mut tx, sub, true)
                .await?
                .context("account not found")?;
            let grant = command.starts_with("grant-");
            let authority = if command.ends_with("account-operator") {
                admin::Authority::AccountOperator
            } else {
                admin::Authority::Platform
            }
            .database_value();
            let current: Option<String> = sqlx::query_scalar(
                "select authority from account_admin where account_id=$1 and revoked_at is null",
            )
            .bind(sub)
            .fetch_optional(&mut *tx)
            .await?;
            ensure!(
                current.as_deref().is_none_or(|role| role == authority),
                "revoke the current administrator role first"
            );
            let modified = if grant {
                ensure!(
                    row.status == "active" && row.activated_at.is_some(),
                    "account must be active and activated"
                );
                sqlx::query(
                    "insert into account_admin(account_id,authority) values($1,$2) on conflict(account_id)
                    do update set authority=$2,revoked_at=null,granted_at=clock_timestamp(),granted_by=null
                    where account_admin.revoked_at is not null",
                )
                .bind(sub).bind(authority)
                .execute(&mut *tx)
                .await?
            } else {
                sqlx::query("update account_admin set revoked_at=clock_timestamp() where account_id=$1 and revoked_at is null and authority=$2")
                    .bind(sub).bind(authority).execute(&mut *tx).await?
            };
            if modified.rows_affected() > 0 {
                revoke_sessions(&mut tx, sub, None, None).await?;
                let mut audit = Audit::new(
                    if grant { "admin_grant" } else { "admin_revoke" },
                    None,
                    Some(sub),
                );
                audit.detail = json!({"authority":authority});
                audit.insert(&mut tx).await?;
            }
            tx.commit().await?;
            println!(
                "{}",
                json!({"sub":sub,"granted":grant,"authority":authority})
            );
        }
        "configure-agent-dpop" if args.len() == 2 => {
            let mode = &args[1];
            ensure!(
                matches!(mode.as_str(), "off" | "optional" | "required"),
                "invalid DPoP mode"
            );
            let mut tx = db.begin().await?;
            let updated = sqlx::query("update client_audience set dpop_mode=$2 where client_id=$1 and audience='agent-api' and enabled")
                .bind(first).bind(mode).execute(&mut *tx).await?;
            ensure!(
                updated.rows_affected() == 1,
                "enabled Agent registration required"
            );
            if mode == "required" {
                sqlx::query("update oauth_grant set revoked_at=clock_timestamp() where client_id=$1 and audience='agent-api' and dpop_jkt is null and revoked_at is null")
                    .bind(first).execute(&mut *tx).await?;
            }
            let mut audit = Audit::new("client_config", None, None);
            audit.target = Some(("oauth_client", first));
            audit.detail = json!({"dpop_mode": mode, "audience":"agent-api"});
            audit.insert(&mut tx).await?;
            tx.commit().await?;
        }
        "configure-agent-edge" | "ensure-agent-edge" if args.len() == 2 => {
            let target = first.as_str();
            let enabled = match args[1].as_str() {
                "enable" => true,
                "disable" => false,
                _ => bail!("expected enable or disable"),
            };
            ensure!(
                target == crate::delegation::FIRST_TARGET
                    || crate::delegation::TARGETS.contains(&target),
                "unknown delegated audience"
            );
            let (actor, source, mut scopes) = if target == crate::delegation::FIRST_TARGET {
                (
                    crate::delegation::WORKER,
                    crate::delegation::ROOT,
                    crate::delegation::TARGETS
                        .iter()
                        .flat_map(|target| crate::delegation::target_scopes(target))
                        .copied()
                        .collect::<Vec<_>>(),
                )
            } else {
                (
                    crate::delegation::GATEWAY,
                    crate::delegation::FIRST_TARGET,
                    crate::delegation::target_scopes(target).to_vec(),
                )
            };
            scopes.sort_unstable();
            let scopes: Vec<String> = scopes.into_iter().map(str::to_owned).collect();
            let mut tx = db.begin().await?;
            sqlx::query("select pg_advisory_xact_lock(82751244)")
                .execute(&mut *tx)
                .await?;

            sqlx::query("insert into oauth_client(client_id,name,kind) values($1,$1,'public') on conflict do nothing")
                .bind(actor).execute(&mut *tx).await?;
            sqlx::query("select client_id from oauth_client where client_id=$1 for update")
                .bind(actor)
                .execute(&mut *tx)
                .await?;
            sqlx::query("insert into client_audience(client_id,audience) values($1,$2) on conflict do nothing")
                .bind(actor).bind(target).execute(&mut *tx).await?;
            if command == "ensure-agent-edge" {
                let same: bool = sqlx::query_scalar("select exists (select 1 from delegation_edge
                    where actor_client=$1 and source_aud=$2 and target_aud=$3 and enabled=$4 and allowed_scopes=$5)")
                    .bind(actor).bind(source).bind(target).bind(enabled).bind(&scopes).fetch_one(&mut *tx).await?;
                if same {
                    tx.commit().await?;
                    return Ok(());
                }
            }
            let version: i64 = sqlx::query_scalar("insert into delegation_edge(actor_client,source_aud,target_aud,enabled,allowed_scopes)
                values($1,$2,$3,$4,$5) on conflict(actor_client,source_aud,target_aud) do update
                set enabled=excluded.enabled,allowed_scopes=excluded.allowed_scopes,version=delegation_edge.version+1,updated_at=clock_timestamp()
                returning version").bind(actor).bind(source).bind(target).bind(enabled).bind(scopes)
                .fetch_one(&mut *tx).await?;
            let mut audit = Audit::new("delegation_config", None, None);
            audit.target = Some(("delegation_edge", target));
            audit.detail =
                json!({"actor":actor,"source":source,"version":version,"enabled":enabled});
            audit.insert(&mut tx).await?;
            tx.commit().await?;
            println!(
                "{}",
                json!({"target":target,"enabled":enabled,"version":version})
            );
        }
        "ensure-audit-partitions" if args.as_slice() == ["now"] => {
            sqlx::query("select prepare_audit_partitions()")
                .execute(&db)
                .await?;
        }
        _ => return Err(anyhow!("invalid maintenance command or arguments")),
    }
    io::stdout().flush()?;
    Ok(())
}
