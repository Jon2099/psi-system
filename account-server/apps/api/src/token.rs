use crate::{
    App, Failure, Reply,
    client::{self, Client, Lock},
    json_response,
};
use account_identity::{constant_eq, is_token, is_verifier, pkce, random_token, sha256};
use account_oidc::{AccessClaims, IdClaims};
use account_storage::{Audit, Session, account, lock_session, now};
use axum::{
    Form,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

pub(crate) const LOGIN_NAME_SCOPE: &str = "account.self.login_name";

pub(crate) fn login_name_audience(audience: &str) -> bool {
    matches!(audience, "psi-api" | "finance-api")
}

#[derive(Default, Deserialize)]
pub struct TokenRequest {
    grant_type: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    code: Option<String>,
    code_verifier: Option<String>,
    redirect_uri: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
    scope: Option<String>,
}

#[derive(Deserialize)]
pub struct RevokeRequest {
    client_id: Option<String>,
    client_secret: Option<String>,
    token: String,
}

#[derive(FromRow)]
struct Grant {
    dpop_jkt: Option<String>,
    id: Uuid,
    session_id: Uuid,
    audience: String,
    scopes: Vec<String>,
    revoked_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct Code {
    redirect_uri: String,
    nonce: String,
    pkce_s256_challenge: String,
    expires_at: DateTime<Utc>,
    used_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct Refresh {
    id: Uuid,
    expires_at: DateTime<Utc>,
    used_at: Option<DateTime<Utc>>,
}

fn invalid_grant() -> Failure {
    Failure::oauth(400, "invalid_grant")
}
fn invalid_request() -> Failure {
    Failure::oauth(400, "invalid_request")
}
fn invalid_client() -> Failure {
    Failure::oauth(401, "invalid_client")
}

fn credentials(
    headers: &HeaderMap,
    id: Option<String>,
    secret: Option<String>,
) -> Reply<(String, Option<String>)> {
    let (id, secret) = if let Some(auth) = headers.get(header::AUTHORIZATION) {
        let (scheme, value) = auth
            .to_str()
            .ok()
            .and_then(|s| s.split_once(' '))
            .ok_or_else(invalid_client)?;
        if !scheme.eq_ignore_ascii_case("Basic") || secret.is_some() {
            return Err(invalid_client());
        }
        let value = String::from_utf8(STANDARD.decode(value).map_err(|_| invalid_client())?)
            .map_err(|_| invalid_client())?;
        let (basic_id, basic_secret) = value.split_once(':').ok_or_else(invalid_client)?;
        let decode = |value: &str| {
            url::form_urlencoded::parse(format!("x={value}").as_bytes())
                .next()
                .expect("static key")
                .1
                .into_owned()
        };
        let basic_id = decode(basic_id);
        if id.as_ref().is_some_and(|id| id != &basic_id) {
            return Err(invalid_client());
        }
        (basic_id, Some(decode(basic_secret)))
    } else {
        (id.ok_or_else(invalid_client)?, secret)
    };
    if !client::identifier(&id) {
        return Err(invalid_client());
    }
    Ok((id, secret))
}

async fn authenticated_client(
    db: &mut PgConnection,
    id: &str,
    secret: Option<&str>,
) -> Reply<Client> {
    let client = client::lookup(db, id, Lock::Share)
        .await?
        .filter(|client| client.enabled)
        .ok_or_else(invalid_client)?;
    if !client.valid_secret(secret, now(db).await?) {
        return Err(invalid_client());
    }
    Ok(client)
}

pub async fn lock_audience(db: &mut PgConnection, client: &str, audience: &str) -> Reply<bool> {
    Ok(sqlx::query_scalar::<_, bool>(
        "select enabled from client_audience where client_id=$1 and audience=$2 for share",
    )
    .bind(client)
    .bind(audience)
    .fetch_optional(db)
    .await?
    .unwrap_or(false))
}

async fn grant(
    db: &mut PgConnection,
    credential: &[u8],
    is_code: bool,
    id: &str,
) -> Reply<Option<Grant>> {
    let join = if is_code {
        "authorization_code x on x.grant_id=g.id and x.code_digest=$1"
    } else {
        "refresh_token x on x.grant_id=g.id and x.token_digest=$1"
    };
    Ok(sqlx::query_as(&format!(
        "select g.id,g.session_id,g.client_id,g.audience,g.scopes,g.revoked_at,g.dpop_jkt
        from oauth_grant g join {join} where g.client_id=$2"
    ))
    .bind(credential)
    .bind(id)
    .fetch_optional(db)
    .await?)
}

async fn refresh_row(db: &mut PgConnection, digest: &[u8]) -> Reply<Refresh> {
    sqlx::query_as(
        "select id,expires_at,used_at from refresh_token where token_digest=$1 for update",
    )
    .bind(digest)
    .fetch_optional(db)
    .await?
    .ok_or_else(invalid_grant)
}

async fn lock_grant(db: &mut PgConnection, id: Uuid) -> Reply<Grant> {
    sqlx::query_as("select * from oauth_grant where id=$1 for update")
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(invalid_grant)
}

async fn revoke_grant(
    db: &mut PgConnection,
    id: Uuid,
    session: &Session,
    reason: &str,
) -> Reply<()> {
    let result = sqlx::query(
        "update oauth_grant set revoked_at=clock_timestamp() where id=$1 and revoked_at is null",
    )
    .bind(id)
    .execute(&mut *db)
    .await?;
    if result.rows_affected() > 0 {
        let id = id.to_string();
        let mut audit = Audit::new("token_revoke", None, Some(session.account_id));
        audit.target = Some(("oauth_grant", &id));
        audit.detail = json!({"cause":reason});
        audit.insert(db).await?;
    }
    Ok(())
}

fn token_permit<'a>(app: &'a App, headers: &HeaderMap) -> Reply<tokio::sync::SemaphorePermit<'a>> {
    app.token_limit
        .acquire(crate::browser::trusted_source(app, headers))
        .map_err(|seconds| {
            Failure(
                StatusCode::TOO_MANY_REQUESTS,
                json!({"error":"rate_limit_exceeded"}),
                Some(seconds),
            )
        })
}

pub async fn token(
    State(app): State<App>,
    headers: HeaderMap,
    Form(mut request): Form<TokenRequest>,
) -> Reply {
    let _permit = token_permit(&app, &headers)?;
    let is_code = match request.grant_type.as_deref() {
        Some("authorization_code") => true,
        Some("refresh_token") => false,
        Some(_) => return Err(Failure::oauth(400, "unsupported_grant_type")),
        None => return Err(invalid_request()),
    };
    let credential = (if is_code {
        request.code.as_deref()
    } else {
        request.refresh_token.as_deref()
    })
    .ok_or_else(invalid_request)?;
    if !is_token(credential) {
        return Err(invalid_grant());
    }
    let credential = sha256(credential);
    let (id, secret) = credentials(
        &headers,
        request.client_id.take(),
        request.client_secret.take(),
    )?;
    let mut tx = app.db.begin().await?;
    let client = authenticated_client(&mut tx, &id, secret.as_deref()).await?;
    let target = grant(&mut tx, &credential, is_code, &id)
        .await?
        .ok_or_else(invalid_grant)?;
    if !lock_audience(&mut tx, &id, &target.audience).await? {
        return Err(invalid_grant());
    }
    if request
        .resource
        .as_ref()
        .is_some_and(|resource| app.resources.get(resource) != Some(&target.audience))
    {
        return Err(Failure::oauth(400, "invalid_target"));
    }
    if target.audience == crate::delegation::ROOT {
        app.nonce_keys.check_intake(&mut tx).await?;
    }
    if let Some(jkt) = &target.dpop_jkt {
        if let Some(challenge) = crate::dpop::check_token_proof(&app, &headers, jkt).await? {
            return Ok(challenge);
        }
    } else if headers.contains_key("dpop") {
        return Err(Failure::oauth(400, "invalid_dpop_proof"));
    }
    let session = lock_session(&mut tx, target.session_id)
        .await?
        .ok_or_else(invalid_grant)?;
    let grant = lock_grant(&mut tx, target.id).await?;
    if grant.revoked_at.is_some() {
        return Err(invalid_grant());
    }

    let mut scopes = grant.scopes.clone();
    if let Some(requested) = &request.scope {
        if is_code {
            return Err(invalid_request());
        }
        let requested: std::collections::BTreeSet<_> = requested.split_ascii_whitespace().collect();
        if requested.is_empty()
            || requested
                .iter()
                .any(|scope| !scopes.iter().any(|value| value == scope))
        {
            return Err(Failure::oauth(400, "invalid_scope"));
        }
        scopes.retain(|scope| requested.contains(scope.as_str()));
    }
    let authority = crate::admin::Authority::for_request(&grant.audience, grant.scopes.iter());
    if !crate::admin::audience_allowed(&mut tx, session.account_id, authority).await?
        || crate::admin::Authority::for_request(&grant.audience, scopes.iter()) != authority
    {
        return Err(invalid_grant());
    }
    if authority == crate::admin::Authority::Platform {
        scopes.retain(|scope| crate::admin::platform_scope(scope));
    }
    let mut nonce = None;
    let mut previous = None;
    let at = now(&mut tx).await?;
    if is_code {
        let verifier = request
            .code_verifier
            .as_deref()
            .filter(|v| is_verifier(v))
            .ok_or_else(invalid_grant)?;
        let redirect = request
            .redirect_uri
            .as_deref()
            .ok_or_else(invalid_request)?;
        let code: Code = sqlx::query_as(
            "select redirect_uri,nonce,pkce_s256_challenge,expires_at,used_at
            from authorization_code where code_digest=$1 for update",
        )
        .bind(&credential)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(invalid_grant)?;
        if code.redirect_uri != redirect
            || code.used_at.is_some()
            || code.expires_at <= at
            || !constant_eq(
                pkce(verifier).as_bytes(),
                code.pkce_s256_challenge.as_bytes(),
            )
        {
            return Err(invalid_grant());
        }
        let count = sqlx::query(
            "update authorization_code set used_at=clock_timestamp()
            where code_digest=$1 and used_at is null and expires_at>clock_timestamp()",
        )
        .bind(&credential)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if count == 0 {
            return Err(invalid_grant());
        }
        nonce = Some(code.nonce);
    } else {
        if !client.allow_refresh || !grant.scopes.iter().any(|scope| scope == "offline_access") {
            return Err(invalid_grant());
        }
        let refresh = refresh_row(&mut tx, &credential).await?;
        if refresh.used_at.is_some() {
            revoke_grant(&mut tx, grant.id, &session, "refresh_replay").await?;
            tx.commit().await?;
            return Err(invalid_grant());
        }
        let count = sqlx::query(
            "update refresh_token set used_at=clock_timestamp()
            where id=$1 and used_at is null and expires_at>clock_timestamp()",
        )
        .bind(refresh.id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if refresh.expires_at <= at || count == 0 {
            return Err(invalid_grant());
        }
        previous = Some(refresh.id);
    }

    let issued_at = now(&mut tx).await?;
    let iat = issued_at.timestamp();
    let exp = (iat + 300).min(session.expires_at.timestamp());
    if exp <= iat
        || session
            .expires_at
            .signed_duration_since(issued_at)
            .num_seconds()
            < 1
    {
        return Err(invalid_grant());
    }
    let claim_scope = scopes.join(" ");
    let org_id: Option<Uuid> =
        sqlx::query_scalar("select org_id from agent_grant_context where grant_id=$1")
            .bind(grant.id)
            .fetch_optional(&mut *tx)
            .await?;
    if grant.audience == crate::delegation::ROOT && org_id.is_none() {
        return Err(invalid_grant());
    }
    let claim = AccessClaims {
        cnf: grant.dpop_jkt.map(|jkt| account_oidc::Confirmation { jkt }),
        org_id,
        iss: app.issuer.clone(),
        sub: session.account_id,
        aud: grant.audience.clone(),
        client_id: id.clone(),
        sid: session.id,
        grant_id: grant.id,
        jti: Uuid::now_v7(),
        scope: claim_scope.clone(),
        iat,
        exp,
    };
    let token = app.keys.sign("at+jwt", &claim).await?;
    let mut response = json!({"access_token":token,"token_type":if claim.cnf.is_some() {"DPoP"} else {"Bearer"},"expires_in":exp-iat,"scope":claim_scope});
    if let Some(nonce) = nonce {
        let preferred_username = if login_name_audience(&grant.audience)
            && scopes.iter().any(|scope| scope == LOGIN_NAME_SCOPE)
        {
            Some(
                account(&mut tx, session.account_id, false)
                    .await?
                    .ok_or_else(invalid_grant)?
                    .login_name,
            )
        } else {
            None
        };
        response["id_token"] = json!(
            app.keys
                .sign(
                    "JWT",
                    &IdClaims {
                        iss: app.issuer.clone(),
                        sub: session.account_id,
                        aud: id,
                        sid: session.id,
                        auth_time: session.authenticated_at.timestamp(),
                        nonce,
                        preferred_username,
                        iat,
                        exp,
                    }
                )
                .await?
        );
    }
    if client.allow_refresh && grant.scopes.iter().any(|scope| scope == "offline_access") {
        let refresh = random_token();
        sqlx::query("insert into refresh_token(id,grant_id,token_digest,previous_id,expires_at,issued_at) values($1,$2,$3,$4,$5,$6)")
            .bind(Uuid::now_v7()).bind(grant.id).bind(sha256(&refresh)).bind(previous).bind(session.expires_at).bind(issued_at)
            .execute(&mut *tx).await?;
        response["refresh_token"] = json!(refresh);
    }
    let remaining = exp - now(&mut tx).await?.timestamp();
    if remaining <= 0 {
        return Err(invalid_grant());
    }
    response["expires_in"] = json!(remaining);
    tx.commit().await?;
    Ok(json_response(200, response))
}

pub async fn revoke(
    State(app): State<App>,
    headers: HeaderMap,
    Form(body): Form<RevokeRequest>,
) -> Reply {
    let _permit = token_permit(&app, &headers)?;
    let (id, secret) = credentials(&headers, body.client_id, body.client_secret)?;
    let mut tx = app.db.begin().await?;
    authenticated_client(&mut tx, &id, secret.as_deref()).await?;
    if is_token(&body.token)
        && let Some(target) = grant(&mut tx, &sha256(&body.token), false, &id).await?
        && lock_audience(&mut tx, &id, &target.audience).await?
        && let Some(session) = lock_session(&mut tx, target.session_id).await?
    {
        revoke_grant(&mut tx, target.id, &session, "client_revocation").await?;
    }
    tx.commit().await?;
    Ok(StatusCode::OK.into_response())
}

pub async fn active(db: &mut PgConnection, claims: &AccessClaims) -> Reply<bool> {
    Ok(sqlx::query_scalar(
        "select $6 > extract(epoch from clock_timestamp()) and exists(
        select 1 from oauth_grant g join login_session s on s.id=g.session_id
        join account a on a.id=s.account_id join oauth_client c on c.client_id=g.client_id
        join client_audience ca on ca.client_id=g.client_id and ca.audience=g.audience
        where g.id=$1 and s.id=$2 and a.id=$3 and c.client_id=$4 and g.audience=$5
        and a.status='active' and a.activated_at is not null and c.enabled and ca.enabled
        and case when $8='business' then
            not exists(select 1 from account_admin p where p.account_id=a.id and p.revoked_at is null and p.authority='platform')
          else exists(select 1 from account_admin p where p.account_id=a.id and p.revoked_at is null and p.authority=$8) end
        and g.dpop_jkt is not distinct from $7 and g.revoked_at is null and s.revoked_at is null and s.expires_at>clock_timestamp())",
    )
    .bind(claims.grant_id)
    .bind(claims.sid)
    .bind(claims.sub)
    .bind(&claims.client_id)
    .bind(&claims.aud)
    .bind(claims.exp)
    .bind(claims.cnf.as_ref().map(|c| c.jkt.as_str()))
    .bind(crate::admin::Authority::for_request(&claims.aud, claims.scope.split_ascii_whitespace()).database_value())
    .fetch_one(db)
    .await?)
}
