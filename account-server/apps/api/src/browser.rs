use crate::{
    App, Failure, Reply,
    admin::verify_with_budget,
    client::{self, Lock},
    token::{LOGIN_NAME_SCOPE, lock_audience, login_name_audience},
};
use account_identity::{digest, is_token, login_name, random_token, sha256};
use account_storage::{Audit, Session, cookie_session, lock_session, now, revoke_sessions};
use axum::{
    Form, Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use chrono::Duration;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection};
use std::net::IpAddr;
use url::Url;
use uuid::Uuid;

pub const SSO: &str = "__Host-psi_sso";
const FLOW: &str = "__Host-psi_flow";
const FLOW_SECONDS: i64 = 300;

#[derive(Deserialize)]
pub struct AuthorizationQuery {
    dpop_jkt: Option<String>,
    client_id: String,
    redirect_uri: String,
    response_type: String,
    scope: String,
    state: String,
    nonce: String,
    code_challenge: String,
    code_challenge_method: String,
    resource: Option<String>,
    prompt: Option<String>,
    max_age: Option<u32>,
    org_id: Option<Uuid>,
    resume_grant_id: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
struct Authorization {
    #[serde(default)]
    dpop_jkt: Option<String>,
    client_id: String,
    redirect_uri: String,
    audience: String,
    state: String,
    nonce: String,
    challenge: String,
    scopes: Vec<String>,
    #[serde(default)]
    org_id: Option<Uuid>,
    #[serde(default)]
    force_consent: bool,
    #[serde(default)]
    delegation: Vec<crate::delegation::Edge>,
}

#[derive(Deserialize)]
pub struct LoginForm {
    interaction: String,
    csrf_token: String,
    login_name: String,
    password: String,
}

#[derive(Deserialize)]
pub struct ConsentForm {
    interaction: String,
    csrf_token: String,
    decision: String,
}

#[derive(Default, Deserialize)]
pub struct LogoutQuery {
    client_id: Option<String>,
    post_logout_redirect_uri: Option<String>,
    state: Option<String>,
    id_token_hint: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct Logout {
    client_id: Option<String>,
    redirect_uri: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
pub struct LogoutForm {
    interaction: String,
    csrf_token: String,
}

#[derive(Deserialize)]
pub struct ResumeAuthorization {
    grant_id: Uuid,
    #[serde(flatten)]
    authorization: AuthorizationQuery,
}

pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|item| item.trim().split_once('='))
        .find_map(|(key, value)| (key == name && is_token(value)).then(|| value.to_owned()))
}

fn set_cookie(response: &mut Response, name: &str, value: &str, max_age: i64) {
    let value =
        format!("{name}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={max_age}");
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&value).expect("random base64 cookie"),
    );
}

pub fn same_origin(app: &App, headers: &HeaderMap) -> Reply<()> {
    if headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) != Some(app.issuer.as_str()) {
        return Err(Failure::api(403, "ORIGIN_MISMATCH"));
    }
    Ok(())
}

pub(crate) const PAGE_CSS: &str = "\
:root{color-scheme:light;--ink:#152120;--ink-soft:#263a35;--quiet:#51605e;--rule:#e1eae6;--control:#bfd0ca;--surface:#fff;--surface-subtle:#f6f9f8;--accent:#176d64;--accent-hover:#125851;--accent-soft:#e3f0ec;--danger-bg:#fff0ee;--danger-ink:#922e2a;--danger-border:#f2cac6;--shadow:0 1px 2px rgba(21,33,32,.04),0 12px 32px -12px rgba(21,33,32,.11)}\
*{box-sizing:border-box}\
body{margin:0;min-height:100dvh;min-width:320px;display:grid;place-items:center;padding:20px 16px;font-family:\"IBM Plex Sans\",\"PingFang SC\",\"Hiragino Sans GB\",\"Microsoft YaHei\",system-ui,sans-serif;font-size:14px;line-height:1.5;color:var(--ink);background:radial-gradient(circle at 20% 15%,rgba(23,109,100,.09),transparent 45%),radial-gradient(circle at 82% 78%,rgba(23,109,100,.06),transparent 50%),#edf3f1;-webkit-font-smoothing:antialiased}\
main{width:100%;max-width:420px;padding:28px 28px 30px;background:var(--surface);border:1px solid var(--rule);border-radius:16px;box-shadow:var(--shadow)}\
.brand{display:inline-flex;align-items:center;gap:9px;margin-bottom:18px;font-size:13px;font-weight:600;color:var(--quiet);letter-spacing:.01em}\
.mark{position:relative;width:16px;height:16px;border:2px solid var(--accent);border-radius:4px;background:rgba(23,109,100,.08);flex-shrink:0}\
.mark::after{position:absolute;content:\"\";inset:3px 0 auto;height:2px;background:var(--accent)}\
h1{margin:0 0 8px;font-size:22px;font-weight:600;line-height:1.35;letter-spacing:-.01em}\
p{margin:0;line-height:1.6}\
.desc{color:var(--quiet);margin-bottom:4px}\
.desc+.btn{margin-top:16px}\
form{display:grid;gap:16px;margin-top:18px}\
.field{display:grid;gap:6px}\
label{font-size:13px;font-weight:500;color:var(--ink-soft)}\
input,button,.btn{font:inherit;min-height:44px;border-radius:8px;transition:background-color 150ms ease,border-color 150ms ease,box-shadow 150ms ease,transform 120ms ease}\
input{width:100%;padding:0 12px;border:1px solid var(--control);background:var(--surface);color:var(--ink)}\
input:focus{outline:none;border-color:var(--accent);box-shadow:0 0 0 3px rgba(23,109,100,.14)}\
button,.btn{display:inline-flex;align-items:center;justify-content:center;padding:0 16px;border:1px solid var(--control);background:var(--surface);color:var(--ink);font-weight:500;text-decoration:none;cursor:pointer}\
button:hover,.btn:hover{background:var(--surface-subtle)}\
button:active,.btn:active{transform:scale(.985)}\
:focus-visible{outline:2px solid var(--accent);outline-offset:2px}\
.primary{color:#fff;border-color:var(--accent);background:var(--accent)}\
.primary:hover{background:var(--accent-hover);border-color:var(--accent-hover)}\
.submit-btn{width:100%;margin-top:4px}\
.btn-group{display:grid;grid-template-columns:1fr 1fr;gap:10px;margin-top:4px}\
.alert{padding:10px 12px;border-radius:8px;background:var(--danger-bg);border:1px solid var(--danger-border);color:var(--danger-ink);font-size:13px}\
.summary{display:grid;gap:10px;padding:14px;border-radius:10px;background:var(--surface-subtle);border:1px solid var(--rule);font-size:13px}\
.summary p{color:var(--ink-soft);overflow-wrap:anywhere}\
.code{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:12px;color:var(--ink)}\
.scopes{display:flex;flex-wrap:wrap;gap:6px;margin-top:4px}\
.scope{display:inline-block;padding:2px 8px;border-radius:5px;background:var(--surface);border:1px solid var(--rule);color:var(--ink)}\
.access-details summary{cursor:pointer;color:var(--ink-soft)}\
.access-details .code{margin-top:6px;overflow-wrap:anywhere}\
@media (max-width:460px){main{padding:22px 18px 24px}.btn-group{grid-template-columns:1fr}}\
@media (prefers-reduced-motion:reduce){*,*::before,*::after{transition:none!important}}";

fn html(status: StatusCode, title: &str, contents: &str) -> Response {
    (status, Html(format!("<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\">\
        <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{title}</title>\
        <style>{PAGE_CSS}</style></head>\
        <body><main><div class=\"brand\" aria-hidden=\"true\"><span class=\"mark\"></span><span>PSI 账号中心</span></div><h1>{title}</h1>{contents}</main></body></html>"))).into_response()
}

fn escaped(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

struct FormBinding {
    interaction: String,
    csrf: String,
    browser: String,
}

impl FormBinding {
    fn fresh(headers: &HeaderMap) -> Self {
        Self {
            interaction: random_token(),
            csrf: random_token(),
            browser: cookie(headers, FLOW).unwrap_or_else(random_token),
        }
    }

    async fn insert(
        &self,
        db: &mut PgConnection,
        kind: &str,
        client: Option<&str>,
        session: Option<Uuid>,
        params: &impl Serialize,
    ) -> Reply<()> {
        let params = serde_json::to_value(params).map_err(|_| Failure::unavailable())?;
        sqlx::query("insert into oidc_browser_interaction
            (interaction_digest,browser_digest,csrf_digest,kind,client_id,session_id,request_params,expires_at)
            values($1,$2,$3,$4,$5,$6,$7,clock_timestamp()+make_interval(secs=>$8))")
            .bind(sha256(&self.interaction)).bind(sha256(&self.browser)).bind(sha256(&self.csrf))
            .bind(kind).bind(client).bind(session).bind(params).bind(FLOW_SECONDS as f64)
            .execute(db).await?;
        Ok(())
    }

    fn form(&self, title: &str, action: &str, content: &str) -> Response {
        let mut response = form_html(
            StatusCode::OK,
            title,
            action,
            &self.interaction,
            &self.csrf,
            content,
        );
        set_cookie(&mut response, FLOW, &self.browser, FLOW_SECONDS);
        response
    }
}

fn form_html(
    status: StatusCode,
    title: &str,
    action: &str,
    id: &str,
    csrf: &str,
    content: &str,
) -> Response {
    let mut response = html(
        status,
        title,
        &format!(
            "<form method=\"post\" action=\"{action}\">\
       <input type=\"hidden\" name=\"interaction\" value=\"{}\">\
       <input type=\"hidden\" name=\"csrf_token\" value=\"{}\">{content}</form>",
            escaped(id),
            escaped(csrf)
        ),
    );
    // no-referrer makes Chromium send Origin: null on even a same-origin form POST.
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin"),
    );
    response
}

const LOGIN_INPUTS: &str = "<div class=\"field\"><label for=\"login_name\">登录名</label>\
    <input id=\"login_name\" name=\"login_name\" maxlength=\"128\" autocomplete=\"username\" placeholder=\"请输入登录名\" autofocus required></div>\
    <div class=\"field\"><label for=\"password\">口令</label>\
    <input id=\"password\" type=\"password\" name=\"password\" maxlength=\"128\" autocomplete=\"current-password\" placeholder=\"请输入口令\" required></div>\
    <button type=\"submit\" class=\"primary submit-btn\">登录</button>";

#[derive(FromRow)]
struct Interaction {
    session_id: Option<Uuid>,
    request_params: Value,
    consumed: bool,
}

fn invalid() -> Failure {
    Failure::oauth(400, "invalid_request")
}
fn stale() -> Failure {
    Failure::api(409, "INTERACTION_EXPIRED")
}

async fn interaction(
    app: &App,
    headers: &HeaderMap,
    id: &str,
    csrf: &str,
    kind: &str,
) -> Reply<Interaction> {
    same_origin(app, headers)?;
    if !is_token(id) || !is_token(csrf) {
        return Err(stale());
    }
    let browser = cookie(headers, FLOW).ok_or_else(stale)?;
    sqlx::query_as("select session_id,request_params,(consumed_at is not null) as consumed
        from oidc_browser_interaction where interaction_digest=$1 and browser_digest=$2 and csrf_digest=$3
        and kind=$4 and expires_at>clock_timestamp()")
        .bind(sha256(id)).bind(sha256(&browser)).bind(sha256(csrf)).bind(kind)
        .fetch_optional(&app.db).await?.ok_or_else(stale)
}

fn params<T: DeserializeOwned>(interaction: &Interaction) -> Reply<T> {
    serde_json::from_value(interaction.request_params.clone()).map_err(|_| Failure::unavailable())
}

async fn consume(db: &mut PgConnection, id: &str) -> Reply<()> {
    let changed = sqlx::query(
        "update oidc_browser_interaction set consumed_at=clock_timestamp()
        where interaction_digest=$1 and consumed_at is null and expires_at>clock_timestamp()",
    )
    .bind(sha256(id))
    .execute(db)
    .await?;
    if changed.rows_affected() == 0 {
        return Err(stale());
    }
    Ok(())
}

fn redirect(uri: &str, pairs: &[(&str, &str)], status: StatusCode) -> Reply {
    let mut url = Url::parse(uri).map_err(|_| invalid())?;
    if !pairs.is_empty() {
        url.query_pairs_mut().extend_pairs(pairs.iter().copied());
    }
    let location = HeaderValue::from_str(url.as_ref()).map_err(|_| invalid())?;
    Ok((status, [(header::LOCATION, location)]).into_response())
}

// A browser follows a 303 from a form under the originating form-action policy.
// Complete the same-origin POST first, then navigate to the registered callback.
fn complete_form_navigation(headers: &HeaderMap, response: Response) -> Reply {
    if response.status() != StatusCode::SEE_OTHER
        || headers.get("sec-fetch-mode").and_then(|v| v.to_str().ok()) != Some("navigate")
    {
        return Ok(response);
    }
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(invalid)?;
    let target = escaped(location);
    let body = format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta http-equiv="refresh" content="0;url={target}"><title>返回应用</title></head><body><a href="{target}">返回应用</a></body></html>"#
    );
    Ok(Html(body).into_response())
}

fn callback(
    app: &App,
    request: &Authorization,
    key: &str,
    value: &str,
    status: StatusCode,
) -> Reply {
    redirect(
        &request.redirect_uri,
        &[
            (key, value),
            ("state", &request.state),
            ("iss", &app.issuer),
        ],
        status,
    )
}

fn authorization_response(
    app: &App,
    request: &Authorization,
    json_response: bool,
    key: &str,
    value: &str,
) -> Reply {
    if json_response {
        let mut body = json!({"state": request.state, "iss": app.issuer});
        body[key] = json!(value);
        Ok(Json(body).into_response())
    } else {
        callback(app, request, key, value, StatusCode::FOUND)
    }
}

async fn current(db: &mut PgConnection, headers: &HeaderMap) -> Reply<Option<Session>> {
    if let Some(value) = cookie(headers, SSO) {
        return Ok(cookie_session(db, &sha256(&value)).await?);
    }
    Ok(None)
}

async fn valid_redirect(
    db: &mut PgConnection,
    client: &str,
    uri: &str,
    logout: bool,
) -> Reply<bool> {
    let table = if logout {
        "client_post_logout_redirect"
    } else {
        "client_redirect"
    };
    Ok(sqlx::query_scalar(&format!(
        "select exists(select 1 from {table} where client_id=$1 and redirect_uri=$2)"
    ))
    .bind(client)
    .bind(uri)
    .fetch_one(db)
    .await?)
}

fn known_scopes(input: &str, audience: &str) -> Option<Vec<String>> {
    let scopes: std::collections::BTreeSet<_> = input.split_ascii_whitespace().collect();
    let separated = !scopes.contains(crate::admin::ORGANIZATION_SCOPE)
        || scopes
            .iter()
            .all(|scope| crate::admin::platform_scope(scope));
    (separated
        && scopes.contains("openid")
        && scopes.iter().all(|scope| match *scope {
            "openid" | "offline_access" => true,
            LOGIN_NAME_SCOPE => login_name_audience(audience),
            "account.admin"
            | "account.read"
            | "client.write"
            | crate::admin::ORGANIZATION_SCOPE => audience == "psi-account-admin",
            scope => audience == crate::delegation::ROOT && crate::delegation::read_scope(scope),
        }))
    .then(|| scopes.into_iter().map(str::to_owned).collect())
}

#[cfg(test)]
#[test]
fn page_css_is_safe_for_inline_csp_hash() {
    assert!(!PAGE_CSS.to_ascii_lowercase().contains("</style"));
}

#[cfg(test)]
#[test]
fn organization_admin_scope_is_limited_to_account_admin() {
    let requested = "openid organization.admin";
    assert!(known_scopes(requested, "psi-account-admin").is_some());
    assert!(
        known_scopes(
            "openid organization.admin account.admin",
            "psi-account-admin"
        )
        .is_none()
    );
    assert!(
        known_scopes(
            "openid organization.admin account.read",
            "psi-account-admin"
        )
        .is_none()
    );
    for audience in ["psi-api", "finance-api", crate::delegation::ROOT] {
        assert!(known_scopes(requested, audience).is_none());
    }
}

#[test]
fn login_name_scope_is_limited_to_business_sign_in() {
    let request = format!("openid {LOGIN_NAME_SCOPE}");
    for audience in ["psi-api", "finance-api"] {
        assert!(known_scopes(&request, audience).is_some());
    }
    for audience in ["psi-account-admin", crate::delegation::ROOT] {
        assert!(known_scopes(&request, audience).is_none());
        assert!(known_scopes("openid", audience).is_some());
    }
}

async fn check_audience(
    db: &mut PgConnection,
    session: &Session,
    request: &Authorization,
) -> Reply<bool> {
    let authority = crate::admin::Authority::for_request(&request.audience, request.scopes.iter());
    crate::admin::audience_allowed(db, session.account_id, authority).await
}

async fn consent_needed(
    db: &mut PgConnection,
    request: &Authorization,
    session: &Session,
) -> Reply<bool> {
    if request.org_id.is_some() || request.force_consent {
        return Ok(true);
    }
    if !request
        .scopes
        .iter()
        .any(|scope| scope == "offline_access" || scope == LOGIN_NAME_SCOPE)
    {
        return Ok(false);
    }
    let approved: bool = sqlx::query_scalar("select exists(select 1 from oauth_grant
        where session_id=$1 and client_id=$2 and audience=$3 and revoked_at is null and scopes @> $4)")
        .bind(session.id).bind(&request.client_id).bind(&request.audience).bind(&request.scopes).fetch_one(db).await?;
    Ok(!approved)
}

async fn resumable_grant(
    db: &mut PgConnection,
    request: &Authorization,
    session: &Session,
    grant: Uuid,
) -> sqlx::Result<bool> {
    let approved: bool = sqlx::query_scalar(
        "select exists(select 1 from oauth_grant g
         left join agent_grant_context c on c.grant_id=g.id
         where g.id=$1 and g.session_id=$2 and g.client_id=$3 and g.audience=$4
         and g.revoked_at is null and g.scopes @> $5 and c.org_id is not distinct from $6
         for share of g)",
    )
    .bind(grant)
    .bind(session.id)
    .bind(&request.client_id)
    .bind(&request.audience)
    .bind(&request.scopes)
    .bind(request.org_id)
    .fetch_one(&mut *db)
    .await?;
    if !approved || request.org_id.is_none() {
        return Ok(approved);
    }
    crate::delegation::matches_grant(db, grant, &request.delegation).await
}

async fn consent_page(
    app: &App,
    db: &mut PgConnection,
    headers: &HeaderMap,
    request: &Authorization,
    session: &Session,
    client_name: &str,
) -> Reply {
    let binding = FormBinding::fresh(headers);
    binding
        .insert(
            db,
            "consent",
            Some(&request.client_id),
            Some(session.id),
            request,
        )
        .await?;
    let organization = request
        .org_id
        .and_then(|id| app.consent_organizations.get(&id))
        .map(String::as_str);
    let content = consent_content(request, client_name, organization);
    Ok(binding.form("确认授权", "/session/authorize", &content))
}

fn scope_label(scope: &str) -> &str {
    match scope {
        "openid" => "确认账号身份",
        "offline_access" => "会话续期",
        LOGIN_NAME_SCOPE => "显示登录名",
        "account.admin" => "管理账号",
        crate::admin::ORGANIZATION_SCOPE => "绑定和恢复企业管理员",
        "account.read" => "查看账号目录",
        "client.write" => "管理应用接入配置",
        "account.self.read" => "查看本人账号状态",
        "account.directory.read" => "查看获准的成员账号状态",
        "psi.inventory.read" => "查看库存与报损",
        "psi.lot.read" => "查看批次追溯",
        "psi.order.read" => "查看采购和销售订单",
        "psi.member.read" => "查看进销存成员及权限",
        "finance.items.read" => "查看应收应付",
        "finance.allocations.read" => "查看核销记录",
        "finance.instructions.read" => "查看资金指令",
        "finance.differences.read" => "查看财务对账差异",
        "finance.member.read" => "查看财务成员及权限",
        "payment.operations.read" => "查看支付渠道执行状态",
        "payment.refunds.read" => "查看渠道退款",
        "payment.differences.read" => "查看渠道账单差异",
        _ => "其他已登记权限",
    }
}

fn consent_content(
    request: &Authorization,
    client_name: &str,
    organization: Option<&str>,
) -> String {
    let application = match (request.client_id.as_str(), client_name) {
        (id @ ("psi-web" | "psi-mac-dev-web"), name) if id == name => "PSI 进销存工作台",
        (_, name) => name,
    };
    let resource = match request.audience.as_str() {
        "psi-api" => "进销存服务",
        "finance-api" => "财务服务",
        "psi-account-admin" => "账号管理服务",
        crate::delegation::ROOT => "经营对话",
        _ => "已登记服务",
    };
    let org = request
        .org_id
        .map(|_| match organization {
            Some(name) => format!("<p>授权企业 <strong>{}</strong></p>", escaped(name)),
            None => "<p>为应用所选企业授权。请在技术详情核对企业标识。</p>".into(),
        })
        .unwrap_or_default();
    let org_id = request
        .org_id
        .map(|id| format!("<p>企业标识 {id}</p>"))
        .unwrap_or_default();
    let renewal = if request.scopes.iter().any(|s| s == "offline_access") {
        "<p>应用可在账号会话有效期内自动续期。退出账号中心或撤销授权后需重新授权。</p>"
    } else {
        ""
    };
    let scopes = request
        .scopes
        .iter()
        .map(|s| format!("<span class=\"scope\">{}</span>", scope_label(s)))
        .collect::<String>();
    format!(
        "<p class=\"desc\">允许 <strong>{}</strong> 使用 <strong>{resource}</strong>。</p>\
        <div class=\"summary\">{org}<div><span>权限范围</span><div class=\"scopes\">{scopes}</div></div>{renewal}\
        <details class=\"access-details\"><summary>技术详情</summary><div class=\"code\">\
        <p>应用标识 {}</p><p>服务标识 {}</p>{org_id}<p>权限标识 {}</p></div></details></div>\
        <div class=\"btn-group\"><button type=\"submit\" name=\"decision\" value=\"allow\" class=\"primary\">同意</button>\
        <button type=\"submit\" name=\"decision\" value=\"deny\">拒绝</button></div>",
        escaped(application),
        escaped(&request.client_id),
        escaped(&request.audience),
        escaped(&request.scopes.join("、")),
    )
}

#[test]
fn consent_renders_business_labels_before_technical_details() {
    let request: Authorization = serde_json::from_value(json!({
        "audience": crate::delegation::ROOT,
        "client_id": "psi-mac-dev-web",
        "redirect_uri": "https://workbench.example/auth/callback",
        "state": "state", "nonce": "nonce", "challenge": "challenge",
        "scopes": ["openid", "offline_access", "psi.order.read", "finance.items.read"],
        "org_id": "ec55c332-1c5c-4a64-a47f-ad5dad23fd0d"
    }))
    .unwrap();
    let html = consent_content(&request, "psi-mac-dev-web", Some("甲企业 <测试>"));
    let (visible, details) = html.split_once("<details").unwrap();
    assert!(visible.contains("PSI 进销存工作台"));
    assert!(visible.contains("甲企业 &lt;测试&gt;"));
    assert!(visible.contains("查看采购和销售订单"));
    assert!(visible.contains("查看应收应付"));
    assert!(visible.contains("在账号会话有效期内自动续期"));
    assert!(!visible.contains("psi.order.read"));
    assert!(details.contains("psi.order.read"));
    assert!(details.contains("ec55c332-1c5c-4a64-a47f-ad5dad23fd0d"));
    assert!(consent_content(&request, "工作台", None).contains("请在技术详情核对企业标识"));
}

#[test]
fn consent_labels_every_delegated_read_scope() {
    for target in crate::delegation::TARGETS {
        for scope in crate::delegation::target_scopes(target) {
            assert_ne!(scope_label(scope), "其他已登记权限", "{scope}");
        }
    }
}

async fn issue_code(
    db: &mut PgConnection,
    request: &Authorization,
    session: &Session,
) -> Reply<String> {
    if !crate::dpop::allows_binding(
        db,
        &request.client_id,
        &request.audience,
        request.dpop_jkt.as_deref(),
    )
    .await?
    {
        return Err(invalid());
    }
    let grant = Uuid::now_v7();
    let code = random_token();
    let expires = (now(db).await? + Duration::minutes(2)).min(session.expires_at);
    sqlx::query(
        "insert into oauth_grant(id,session_id,client_id,audience,scopes,dpop_jkt) values($1,$2,$3,$4,$5,$6)",
    )
    .bind(grant)
    .bind(session.id)
    .bind(&request.client_id)
    .bind(&request.audience)
    .bind(&request.scopes)
    .bind(&request.dpop_jkt)
    .execute(&mut *db)
    .await?;
    sqlx::query("insert into authorization_code(code_digest,grant_id,redirect_uri,nonce,pkce_s256_challenge,expires_at)
        values ($1,$2,$3,$4,$5,$6)")
        .bind(sha256(&code)).bind(grant).bind(&request.redirect_uri).bind(&request.nonce).bind(&request.challenge)
        .bind(expires).execute(&mut *db).await?;
    if let Some(org) = request.org_id {
        crate::delegation::attach(db, grant, org, &request.delegation).await?;
    }
    Ok(code)
}

pub async fn authorize(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<AuthorizationQuery>,
) -> Reply {
    let resume = query.resume_grant_id;
    if resume.is_some()
        && (query.prompt.as_deref() != Some("none")
            || !Url::parse(&query.redirect_uri).ok().is_some_and(|url| {
                let origin = url.origin().ascii_serialization();
                app.resume_origins.contains(&origin)
            }))
    {
        return Err(invalid());
    }
    authorize_request(app, headers, query, resume, false).await
}

pub async fn resume_authorization(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<ResumeAuthorization>,
) -> Reply {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let redirect_origin = Url::parse(&form.authorization.redirect_uri)
        .ok()
        .map(|url| url.origin().ascii_serialization());
    if !origin.is_some_and(|origin| app.resume_origins.iter().any(|allowed| allowed == origin))
        || origin != redirect_origin.as_deref()
        || form.authorization.prompt.as_deref() != Some("none")
    {
        return Err(Failure::api(403, "ORIGIN_MISMATCH"));
    }
    authorize_request(app, headers, form.authorization, Some(form.grant_id), true).await
}

async fn authorize_request(
    app: App,
    headers: HeaderMap,
    query: AuthorizationQuery,
    resume: Option<Uuid>,
    json_response: bool,
) -> Reply {
    if !client::identifier(&query.client_id)
        || !client::login_uri(&query.redirect_uri)
        || !bounded(&query.state)
        || !bounded(&query.nonce)
    {
        return Err(invalid());
    }
    let _permit = app
        .authorize_limit
        .acquire(trusted_source(&app, &headers))
        .map_err(|seconds| {
            Failure(
                StatusCode::TOO_MANY_REQUESTS,
                json!({"error":"rate_limit_exceeded"}),
                Some(seconds),
            )
        })?;
    let mut tx = app.db.begin().await?;
    let client = client::lookup(&mut tx, &query.client_id, Lock::Share)
        .await?
        .filter(|client| client.enabled)
        .ok_or_else(invalid)?;
    if !valid_redirect(&mut tx, &query.client_id, &query.redirect_uri, false).await? {
        return Err(invalid());
    }
    let mut request = Authorization {
        dpop_jkt: query.dpop_jkt,
        client_id: query.client_id,
        redirect_uri: query.redirect_uri,
        audience: String::new(),
        state: query.state,
        nonce: query.nonce,
        challenge: query.code_challenge,
        scopes: vec![],
        org_id: query.org_id,
        force_consent: query.prompt.as_deref() == Some("consent"),
        delegation: vec![],
    };
    let error = |error| authorization_response(&app, &request, json_response, "error", error);
    if query.response_type != "code" {
        return error("unsupported_response_type");
    }
    if query.code_challenge_method != "S256" || !is_token(&request.challenge) {
        return error("invalid_request");
    }
    if query
        .prompt
        .as_deref()
        .is_some_and(|p| !matches!(p, "none" | "login" | "consent"))
    {
        return error("invalid_request");
    }
    let audience = if let Some(resource) = &query.resource {
        app.resources.get(resource).cloned()
    } else {
        let candidates: Vec<String> = sqlx::query_scalar(
            "select audience from client_audience where client_id=$1 and enabled limit 2",
        )
        .bind(&request.client_id)
        .fetch_all(&mut *tx)
        .await?;
        if let [only] = candidates.as_slice() {
            app.resources
                .values()
                .any(|value| value == only)
                .then(|| only.to_owned())
        } else {
            None
        }
    };
    let Some(audience) = audience else {
        return error("invalid_target");
    };
    if resume.is_some()
        && audience != crate::delegation::ROOT
        && audience != "psi-account-admin"
        && !login_name_audience(&audience)
    {
        return error("invalid_target");
    }
    if !lock_audience(&mut tx, &request.client_id, &audience).await? {
        return error("invalid_target");
    }
    if !crate::dpop::allows_binding(
        &mut tx,
        &request.client_id,
        &audience,
        request.dpop_jkt.as_deref(),
    )
    .await?
    {
        return error("invalid_request");
    }
    let Some(scopes) = known_scopes(&query.scope, &audience) else {
        return error("invalid_scope");
    };
    if scopes.iter().any(|s| s == "offline_access") && !client.allow_refresh {
        return error("invalid_scope");
    }
    request.audience = audience;
    request.scopes = scopes;
    if request.audience == crate::delegation::ROOT {
        if request.org_id.is_none() {
            return authorization_response(
                &app,
                &request,
                json_response,
                "error",
                "invalid_request",
            );
        }
        request.delegation = match crate::delegation::plan(&mut tx, &request.scopes).await? {
            Some(plan) => plan,
            None => {
                return authorization_response(
                    &app,
                    &request,
                    json_response,
                    "error",
                    "invalid_scope",
                );
            }
        };
    } else if request.org_id.is_some() {
        return authorization_response(&app, &request, json_response, "error", "invalid_request");
    }
    let active = current(&mut tx, &headers).await?;
    let clock = now(&mut tx).await?;
    let force = query.prompt.as_deref() == Some("login")
        || query.max_age == Some(0)
        || active.as_ref().is_some_and(|s| {
            query
                .max_age
                .is_some_and(|age| clock > s.authenticated_at + Duration::seconds(i64::from(age)))
        });
    let silent = query.prompt.as_deref() == Some("none");
    let response = if let Some(s) = active.as_ref().filter(|_| !force)
        && let Some(session) = lock_session(&mut tx, s.id).await?
    {
        if !check_audience(&mut tx, &session, &request).await? {
            return authorization_response(&app, &request, json_response, "error", "access_denied");
        }
        let needs_consent = if let Some(grant) = resume {
            !resumable_grant(&mut tx, &request, &session, grant).await?
        } else {
            consent_needed(&mut tx, &request, &session).await?
        };
        if needs_consent {
            if silent {
                return authorization_response(
                    &app,
                    &request,
                    json_response,
                    "error",
                    "consent_required",
                );
            }
            consent_page(&app, &mut tx, &headers, &request, &session, &client.name).await?
        } else {
            let code = issue_code(&mut tx, &request, &session).await?;
            authorization_response(&app, &request, json_response, "code", &code)?
        }
    } else {
        if silent {
            return authorization_response(
                &app,
                &request,
                json_response,
                "error",
                "login_required",
            );
        }
        let binding = FormBinding::fresh(&headers);
        binding
            .insert(
                &mut tx,
                "login",
                Some(&request.client_id),
                active.map(|s| s.id),
                &request,
            )
            .await?;
        binding.form("登录账号中心", "/session/login", LOGIN_INPUTS)
    };
    tx.commit().await?;
    Ok(response)
}

fn bounded(value: &str) -> bool {
    (1..=1024).contains(&value.len()) && !value.chars().any(char::is_control)
}

async fn lock_request(db: &mut PgConnection, req: &Authorization) -> Reply<client::Client> {
    let client = client::lookup(db, &req.client_id, Lock::Share)
        .await?
        .filter(|c| c.enabled)
        .ok_or_else(stale)?;
    if !lock_audience(db, &req.client_id, &req.audience).await?
        || !valid_redirect(db, &req.client_id, &req.redirect_uri, false).await?
        || (!client.allow_refresh && req.scopes.iter().any(|s| s == "offline_access"))
    {
        return Err(stale());
    }
    Ok(client)
}

pub async fn login(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Reply {
    let ix = interaction(&app, &headers, &form.interaction, &form.csrf_token, "login").await?;
    if ix.consumed {
        return Err(stale());
    }
    let mut request: Authorization = params(&ix)?;
    let key = login_name(&form.login_name).map(|(_, key)| key);
    charge_rate(&app, &headers, key.as_deref().unwrap_or("")).await?;
    let candidate: Option<(Uuid, String)> = sqlx::query_as(
        "select a.id,p.password_hash
        from account a join password_credential p on p.account_id=a.id
        where a.login_key=$1 and a.status='active' and a.activated_at is not null",
    )
    .bind(&key)
    .fetch_optional(&app.db)
    .await?;
    let hash = candidate
        .as_ref()
        .map(|(_, hash)| hash.as_str())
        .unwrap_or(&app.dummy_hash);
    let valid = verify_with_budget(&app, form.password, hash.into()).await?;
    let Some((account_id, hash)) = candidate.filter(|_| valid) else {
        let mut db = app.db.acquire().await?;
        let mut audit = Audit::new("login", None, None);
        audit.outcome = "failure";
        audit.insert(&mut db).await?;
        let content =
            format!("<p role=\"alert\" class=\"alert\">登录名或口令有误。</p>{LOGIN_INPUTS}");
        return Ok(form_html(
            StatusCode::UNAUTHORIZED,
            "登录账号中心",
            "/session/login",
            &form.interaction,
            &form.csrf_token,
            &content,
        ));
    };
    let mut tx = app.db.begin().await?;
    let client = lock_request(&mut tx, &request).await?;
    if request.org_id.is_some() {
        request.delegation = crate::delegation::plan(&mut tx, &request.scopes)
            .await?
            .ok_or_else(stale)?;
    }
    let old = current(&mut tx, &headers).await?;
    if old.as_ref().is_some_and(|s| Some(s.id) != ix.session_id) {
        return Err(stale());
    }

    // When reauthentication switches accounts, lock both subjects in UUID order.
    let subjects = [
        account_id,
        old.as_ref().map_or(account_id, |s| s.account_id),
    ];
    sqlx::query("select id from account where id=any($1) order by id for update")
        .bind(&subjects[..])
        .fetch_all(&mut *tx)
        .await?;
    let mut replace = None;
    if let Some(old) = old {
        replace = lock_session(&mut tx, old.id).await?;
    }
    let still_valid: bool = sqlx::query_scalar("select exists(select 1 from account a join password_credential p on p.account_id=a.id
        where a.id=$1 and a.status='active' and a.activated_at is not null and p.password_hash=$2 and a.login_key=$3)")
        .bind(account_id).bind(hash).bind(key).fetch_one(&mut *tx).await?;
    if !still_valid {
        return Err(stale());
    }
    consume(&mut tx, &form.interaction).await?;
    if let Some(old) = replace {
        revoke_sessions(&mut tx, old.account_id, Some(old.id), None).await?;
    }
    let raw = random_token();
    let authenticated_at = now(&mut tx).await?;
    let session = Session {
        id: Uuid::now_v7(),
        account_id,
        authenticated_at,
        expires_at: authenticated_at + Duration::seconds(app.session_seconds),
    };
    sqlx::query("insert into login_session(id,account_id,cookie_digest,authenticated_at,expires_at) values($1,$2,$3,$4,$5)")
        .bind(session.id).bind(account_id).bind(sha256(&raw)).bind(session.authenticated_at).bind(session.expires_at)
        .execute(&mut *tx).await?;
    let session_id = session.id.to_string();
    let mut audit = Audit::new("login", Some(account_id), Some(account_id));
    audit.target = Some(("login_session", &session_id));
    audit.insert(&mut tx).await?;
    let response = if !check_audience(&mut tx, &session, &request).await? {
        callback(
            &app,
            &request,
            "error",
            "access_denied",
            StatusCode::SEE_OTHER,
        )?
    } else if consent_needed(&mut tx, &request, &session).await? {
        consent_page(&app, &mut tx, &headers, &request, &session, &client.name).await?
    } else {
        let code = issue_code(&mut tx, &request, &session).await?;
        callback(&app, &request, "code", &code, StatusCode::SEE_OTHER)?
    };
    tx.commit().await?;
    let mut response = complete_form_navigation(&headers, response)?;
    set_cookie(&mut response, SSO, &raw, app.session_seconds);
    Ok(response)
}

pub async fn consent(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<ConsentForm>,
) -> Reply {
    match confirm_consent(&app, &headers, &form).await {
        Err(error) if error.1["code"] == "INTERACTION_EXPIRED" => {
            if headers.get("sec-fetch-mode").and_then(|v| v.to_str().ok()) != Some("navigate") {
                return Err(error);
            }
            Ok(html(
                error.0,
                "授权确认已过期",
                &format!(
                    "<p class=\"desc\">本次授权未生效。请回工作台重新登录或发起授权。若原工作台仍开着，可直接回到原标签页。</p>\
                    <a class=\"btn primary\" href=\"{}/\">返回工作台</a>",
                    escaped(&app.workbench_origin)
                ),
            ))
        }
        result => result,
    }
}

async fn confirm_consent(app: &App, headers: &HeaderMap, form: &ConsentForm) -> Reply {
    let ix = interaction(app, headers, &form.interaction, &form.csrf_token, "consent").await?;
    if ix.consumed || !matches!(form.decision.as_str(), "allow" | "deny") {
        return Err(stale());
    }
    let auth: Authorization = params(&ix)?;
    let mut tx = app.db.begin().await?;
    lock_request(&mut tx, &auth).await?;
    if auth.org_id.is_some()
        && form.decision == "allow"
        && crate::delegation::plan(&mut tx, &auth.scopes)
            .await?
            .as_ref()
            != Some(&auth.delegation)
    {
        return Err(stale());
    }
    let current = current(&mut tx, headers)
        .await?
        .filter(|s| Some(s.id) == ix.session_id)
        .ok_or_else(stale)?;
    let session = lock_session(&mut tx, current.id).await?.ok_or_else(stale)?;
    consume(&mut tx, &form.interaction).await?;
    let response = if form.decision == "allow" && check_audience(&mut tx, &session, &auth).await? {
        let code = issue_code(&mut tx, &auth, &session).await?;
        callback(app, &auth, "code", &code, StatusCode::SEE_OTHER)?
    } else {
        callback(app, &auth, "error", "access_denied", StatusCode::SEE_OTHER)?
    };
    tx.commit().await?;
    complete_form_navigation(headers, response)
}

pub(crate) fn trusted_source(app: &App, headers: &HeaderMap) -> Option<String> {
    let trusted_proxy = headers
        .get("x-psi-proxy-token")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            account_identity::constant_eq(value.as_bytes(), app.proxy_token.as_bytes())
        });
    if !trusted_proxy {
        return None;
    }
    let source: IpAddr = headers
        .get("x-psi-client-ip")?
        .to_str()
        .ok()?
        .parse()
        .ok()?;
    Some(match source {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(
            || std::net::Ipv6Addr::from(u128::from(v6) & (u128::MAX << 64)).to_string(),
            |mapped| mapped.to_string(),
        ),
    })
}

pub async fn charge_rate(app: &App, headers: &HeaderMap, login: &str) -> Reply<()> {
    let source = trusted_source(app, headers).ok_or_else(|| {
        tracing::warn!("missing or invalid trusted login source");
        Failure::unavailable()
    })?;
    let runtime = app.runtime.get();
    let mut tx = app.login_db.begin().await?;
    sqlx::query("select set_config('lock_timeout',$1,true)")
        .bind(format!("{}ms", runtime.rate_lock_timeout_ms))
        .execute(&mut *tx)
        .await?;
    let current = now(&mut tx).await?;
    let duration = i64::from(runtime.login_window_secs);
    let started = current.timestamp().div_euclid(duration) * duration;
    let started = chrono::DateTime::from_timestamp(started, 0).ok_or_else(Failure::unavailable)?;
    let dimensions: [(&str, &[&str]); 3] = [
        ("source", &[&source]),
        ("source_login", &[&source, login]),
        ("login", &[login]),
    ];
    let mut denied = false;
    for ((dimension, keys), limit) in dimensions.into_iter().zip(runtime.limits()) {
        let attempts: i32 = sqlx::query_scalar("insert into login_rate_window(window_started_at,dimension,key_digest,attempts)
            values($1,$2,$3,1) on conflict(window_started_at,dimension,key_digest)
            do update set attempts=(least(login_rate_window.attempts::bigint+1,2147483647))::integer returning attempts")
            .bind(started).bind(dimension).bind(digest(&app.rate_hmac,dimension,keys)).fetch_one(&mut *tx).await?;
        if attempts > limit {
            denied = true;
            tracing::info!(dimension, "login rate limit reached");
            break;
        }
    }
    tx.commit().await?;
    if denied {
        let millis = (started + Duration::seconds(duration) - current).num_milliseconds();
        return Err(Failure(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error":"rate_limit_exceeded"}),
            Some(((millis + 999) / 1000).max(1) as u64),
        ));
    }
    Ok(())
}

pub async fn logout_get(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<LogoutQuery>,
) -> Reply {
    logout_start(&app, &headers, query, false).await
}

pub async fn logout_post(
    State(app): State<App>,
    headers: HeaderMap,
    Form(query): Form<LogoutQuery>,
) -> Reply {
    logout_start(&app, &headers, query, true).await
}

async fn logout_start(app: &App, headers: &HeaderMap, query: LogoutQuery, post: bool) -> Reply {
    let LogoutQuery {
        mut client_id,
        post_logout_redirect_uri: redirect_uri,
        state,
        id_token_hint,
    } = query;
    let hint = id_token_hint
        .as_deref()
        .map(|token| {
            app.keys
                .verify_id_hint(token, &app.issuer)
                .ok_or_else(invalid)
        })
        .transpose()?;
    if let Some(hint) = &hint {
        if client_id.as_ref().is_some_and(|client| client != &hint.aud) {
            return Err(invalid());
        }
        client_id = Some(hint.aud.clone());
    }
    if state.as_deref().is_some_and(|state| !bounded(state)) {
        return Err(invalid());
    }

    let mut tx = app.db.begin().await?;
    if let Some(id) = &client_id {
        if !client::identifier(id) || client::lookup(&mut tx, id, Lock::Share).await?.is_none() {
            return Err(invalid());
        }
        if let Some(uri) = &redirect_uri
            && (!client::https_uri(uri) || !valid_redirect(&mut tx, id, uri, true).await?)
        {
            if headers.get("sec-fetch-mode").and_then(|v| v.to_str().ok()) == Some("navigate") {
                return Ok(html(
                    StatusCode::BAD_REQUEST,
                    "无法返回工作台",
                    "<p class=\"desc\">此应用的退出回跳地址未登记，账号中心会话仍在。请先在账号中心确认退出，再联系管理员核对应用的退出设置。</p>\
                    <a class=\"btn primary\" href=\"/oauth/logout\">在账号中心退出</a>",
                ));
            }
            return Err(invalid());
        }
    } else if redirect_uri.is_some() {
        return Err(invalid());
    }
    let Some(session) = current(&mut tx, headers).await? else {
        if post {
            return Ok(html(
                StatusCode::OK,
                "请在账号中心确认退出",
                "<p class=\"desc\">点击下方按钮前往账号中心完成退出。</p><a class=\"btn primary submit-btn\" href=\"/oauth/logout\">打开退出页面</a>",
            ));
        }
        return Ok(logout_result(app));
    };
    if hint
        .as_ref()
        .is_some_and(|hint| hint.sid != session.id || hint.sub != session.account_id)
    {
        return Err(invalid());
    }
    let logout = Logout {
        client_id,
        redirect_uri,
        state,
    };
    let binding = FormBinding::fresh(headers);
    binding
        .insert(
            &mut tx,
            "logout",
            logout.client_id.as_deref(),
            Some(session.id),
            &logout,
        )
        .await?;
    tx.commit().await?;
    Ok(binding.form(
        "退出账号中心",
        "/session/logout",
        "<p class=\"desc\">退出将结束此浏览器中的统一登录。</p><button type=\"submit\" class=\"primary submit-btn\">确认退出</button>",
    ))
}

fn logout_result(app: &App) -> Response {
    html(
        StatusCode::OK,
        "已退出",
        &format!(
            "<p class=\"desc\">此浏览器的账号中心会话已结束。</p>\
            <a class=\"btn primary\" href=\"{}/\" target=\"_blank\" rel=\"noopener noreferrer\">在新标签页打开工作台</a>",
            escaped(&app.workbench_origin)
        ),
    )
}

pub async fn logout_confirm(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<LogoutForm>,
) -> Reply {
    let ix = interaction(
        &app,
        &headers,
        &form.interaction,
        &form.csrf_token,
        "logout",
    )
    .await?;
    let logout: Logout = params(&ix)?;
    let sid = ix.session_id.ok_or_else(stale)?;
    let raw = cookie(&headers, SSO);
    let mut tx = app.db.begin().await?;
    let sso: Option<Uuid> = if let Some(value) = &raw {
        sqlx::query_scalar("select id from login_session where cookie_digest=$1")
            .bind(sha256(value))
            .fetch_optional(&mut *tx)
            .await?
    } else {
        None
    };
    if raw.is_some() && sso != Some(sid) {
        return Err(Failure::api(409, "SESSION_CHANGED"));
    }
    if !ix.consumed {
        if sso != Some(sid) {
            return Err(stale());
        }
        let session = lock_session(&mut tx, sid).await?;
        // A concurrent successful logout may consume the form before this request locks the session.
        let result = sqlx::query(
            "update oidc_browser_interaction set consumed_at=clock_timestamp()
            where interaction_digest=$1 and consumed_at is null and expires_at>clock_timestamp()",
        )
        .bind(sha256(&form.interaction))
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 0 {
            let done: bool = sqlx::query_scalar("select exists(select 1 from oidc_browser_interaction
                where interaction_digest=$1 and consumed_at is not null and expires_at>clock_timestamp())")
                .bind(sha256(&form.interaction)).fetch_one(&mut *tx).await?;
            if !done {
                return Err(stale());
            }
        } else if let Some(session) = session {
            revoke_sessions(&mut tx, session.account_id, Some(sid), None).await?;
            let id = sid.to_string();
            let mut audit =
                Audit::new("logout", Some(session.account_id), Some(session.account_id));
            audit.target = Some(("login_session", &id));
            audit.insert(&mut tx).await?;
        }
    }
    tx.commit().await?;
    let mut response = logout_result(&app);
    if let (Some(client), Some(uri)) = (logout.client_id, logout.redirect_uri) {
        let mut db = app.db.acquire().await?;
        if valid_redirect(&mut db, &client, &uri, true).await? {
            let pairs = logout.state.as_deref().map(|s| [("state", s)]);
            response = redirect(
                &uri,
                pairs.as_ref().map_or(&[], |a| a.as_slice()),
                StatusCode::SEE_OTHER,
            )?;
        }
    }
    let mut response = complete_form_navigation(&headers, response)?;
    set_cookie(&mut response, SSO, "", 0);
    Ok(response)
}
