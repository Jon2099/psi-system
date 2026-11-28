use crate::{
    App, accounts, audit, auth, clearing,
    error::{Error, Result},
    events, funds, membership,
    read::{self, Params, Resource},
    reconciliation, settlement,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    routing::{get, post, put},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

type Answer = (StatusCode, Json<Value>);

#[derive(Clone, Copy)]
struct Write {
    name: &'static str,
    roles: &'static [&'static str],
    status: StatusCode,
}

impl Write {
    fn requires_lock(self) -> bool {
        self.name.starts_with("member.")
    }

    fn subject(self, id: Option<Uuid>, response: &Value) -> Option<Uuid> {
        let field = match self.name {
            "settlement.create" | "settlement.reverse" => "settlement_id",
            "allocation.create" | "allocation.offset" | "allocation.reverse" => "allocation_id",
            "instruction.create" | "instruction.retry" => "instruction_id",
            "bank.create" => "bank_account_id",
            "bank_opening.create" => "opening_balance_id",
            "payee_change.create" => "change_id",
            "opening.create" => "import_id",
            "fee.create" => "fee_id",
            "bank_match.create" => "bank_flow_id",
            "difference.create" => "difference_id",
            _ => return id,
        };
        response[field]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .or(id)
    }
}

#[derive(Clone, Copy)]
enum Read {
    Resource(Resource),
    Aging,
    Access,
    Audit,
    Organizations,
    BankMatch,
    DemoReceipt,
}

pub fn router(app: App) -> Router {
    let mut router = Router::new().route("/healthz", get(health));
    for (base, resource) in [
        ("open-items", Resource::Open),
        ("settlements", Resource::Settlement),
        ("allocations", Resource::Allocation),
        ("fund-instructions", Resource::Instruction),
        ("reconciliation/differences", Resource::Difference),
        ("members", Resource::Member),
        ("bank-accounts", Resource::Bank),
        ("payee-accounts", Resource::Payee),
    ] {
        for path in [format!("/api/v1/{base}"), format!("/api/v1/{base}/{{id}}")] {
            router = router.route(
                &path,
                get(read_handler).layer(Extension(Read::Resource(resource))),
            );
        }
    }
    for (path, query) in [
        ("/api/v1/reports/aging", Read::Aging),
        ("/api/v1/me/access", Read::Access),
        ("/api/v1/me/organizations", Read::Organizations),
        ("/api/v1/members/{id}/audit-events", Read::Audit),
        ("/api/v1/reconciliation/bank-matches/{id}", Read::BankMatch),
    ] {
        router = router.route(path, get(read_handler).layer(Extension(query)));
    }
    let cashier = &["cashier"][..];
    let approver = &["approver"][..];
    let allocator = &["allocator"][..];
    let reconciler = &["reconciler"][..];
    let admin = &["admin"][..];
    let created = StatusCode::CREATED;
    let ok = StatusCode::OK;
    for (path, name, roles, status) in [
        ("settlements", "settlement.create", cashier, created),
        (
            "settlements/{id}/review",
            "settlement.review",
            &["approver", "reconciler"][..],
            ok,
        ),
        (
            "settlements/{id}/reverse",
            "settlement.reverse",
            cashier,
            created,
        ),
        (
            "settlements/{id}/offset",
            "allocation.offset",
            allocator,
            created,
        ),
        (
            "settlements/{id}/allocate",
            "allocation.batch",
            allocator,
            created,
        ),
        ("allocations", "allocation.create", allocator, created),
        (
            "allocations/{id}/reverse",
            "allocation.reverse",
            allocator,
            created,
        ),
        (
            "fund-instructions",
            "instruction.create",
            cashier,
            StatusCode::ACCEPTED,
        ),
        (
            "fund-instructions/{id}/approve",
            "instruction.approve",
            approver,
            StatusCode::ACCEPTED,
        ),
        (
            "fund-instructions/{id}/reject",
            "instruction.reject",
            approver,
            ok,
        ),
        (
            "fund-instructions/{id}/retry",
            "instruction.retry",
            cashier,
            StatusCode::ACCEPTED,
        ),
        (
            "fund-instructions/{id}/confirm-success",
            "instruction.confirm",
            approver,
            ok,
        ),
        ("bank-accounts", "bank.create", admin, created),
        ("bank-accounts/{id}/close", "bank.close", admin, ok),
        (
            "bank-opening-balances",
            "bank_opening.create",
            cashier,
            created,
        ),
        (
            "bank-opening-balances/{id}/approve",
            "bank_opening.approve",
            approver,
            ok,
        ),
        (
            "bank-opening-balances/{id}/post",
            "bank_opening.post",
            &["approver", "reconciler"][..],
            ok,
        ),
        (
            "bank-opening-balances/{id}/reverse",
            "bank_opening.reverse",
            approver,
            created,
        ),
        (
            "payee-account-changes",
            "payee_change.create",
            cashier,
            created,
        ),
        (
            "payee-account-changes/{id}/approve",
            "payee_change.approve",
            approver,
            ok,
        ),
        (
            "payee-account-changes/{id}/reject",
            "payee_change.reject",
            approver,
            ok,
        ),
        ("payee-accounts/{id}/verify", "payee.verify", approver, ok),
        ("opening-imports", "opening.create", cashier, created),
        (
            "opening-imports/{id}/validate",
            "opening.validate",
            cashier,
            ok,
        ),
        (
            "opening-imports/{id}/approve",
            "opening.approve",
            approver,
            ok,
        ),
        (
            "opening-imports/{id}/post",
            "opening.post",
            &["approver", "reconciler"][..],
            ok,
        ),
        (
            "opening-imports/{id}/reverse",
            "opening.reverse",
            approver,
            created,
        ),
        ("fund-fees", "fee.create", reconciler, created),
        (
            "reconciliation/differences",
            "difference.create",
            reconciler,
            created,
        ),
        (
            "reconciliation/differences/{id}/resolve",
            "difference.resolve",
            reconciler,
            ok,
        ),
        (
            "reconciliation/bank-matches",
            "bank_match.create",
            reconciler,
            created,
        ),
        ("members", "member.create", admin, created),
        ("members/{id}/roles", "member.roles", admin, ok),
        ("members/{id}/status", "member.status", admin, ok),
        (
            "members/{id}/target-ref",
            "member.target_ref",
            admin,
            created,
        ),
        (
            "trade-postings/{id}/retry",
            "trade.retry",
            reconciler,
            StatusCode::ACCEPTED,
        ),
    ] {
        let methods = if matches!(name, "member.roles" | "member.status") {
            put(write_handler)
        } else {
            post(write_handler)
        };
        router = router.route(
            &format!("/api/v1/{path}"),
            methods.layer(Extension(Write {
                name,
                roles,
                status,
            })),
        );
    }
    router = router.route("/api/v1/settlements/{id}/allocation-preview", post(preview));
    if app.simulation && app.account.is_none() {
        router = router
            .route("/api/v1/simulation/trade-events", post(demo_deliver))
            .route(
                "/api/v1/simulation/reversal-holds",
                post(write_handler).layer(Extension(Write {
                    name: "simulation.hold",
                    roles: admin,
                    status: created,
                })),
            )
            .route(
                "/api/v1/simulation/trade-entries/{id}",
                get(read_handler).layer(Extension(Read::DemoReceipt)),
            );
    }
    router.with_state(app)
}

async fn health(State(app): State<App>) -> Result<Json<Value>> {
    sqlx::query("SELECT 1").execute(&app.db).await?;
    Ok(Json(json!({"status":"ok"})))
}

async fn demo_deliver(
    State(app): State<App>,
    headers: HeaderMap,
    body: std::result::Result<Json<Value>, JsonRejection>,
) -> Result<Answer> {
    let user = auth::authenticate(&app, &headers, "finance-api").await?;
    let org = auth::org_header(&headers)?;
    let mut conn = app.db.acquire().await?;
    let actor = auth::actor(&mut conn, &user, org, false).await?;
    actor.require(&["admin"])?;
    drop(conn);
    let Json(body) = body.map_err(|_| Error::bad("INVALID_JSON"))?;
    Ok((
        StatusCode::ACCEPTED,
        Json(events::demo_deliver(&app, &actor, body).await?),
    ))
}

async fn preview(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: std::result::Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>> {
    let user = auth::authenticate(&app, &headers, "finance-api").await?;
    let org = auth::org_header(&headers)?;
    let Json(body) = body.map_err(|_| Error::bad("INVALID_JSON"))?;
    let mut tx = app.db.begin().await?;
    let actor = auth::actor(&mut tx, &user, org, true).await?;
    actor.require(&["allocator"])?;
    let value = clearing::preview(&mut tx, &actor, id, body).await?;
    tx.rollback().await?;
    Ok(Json(value))
}

async fn read_handler(
    State(app): State<App>,
    Extension(query): Extension<Read>,
    path: Option<Path<Uuid>>,
    Query(params): Query<Params>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let user = auth::authenticate(&app, &headers, "finance-api").await?;
    let mut tx = app.db.begin().await?;
    let historical = params.contains_key("as_of")
        && matches!(
            query,
            Read::Resource(Resource::Open | Resource::Allocation | Resource::Settlement)
                | Read::Aging
        );
    if !historical {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
    }
    if matches!(query, Read::Organizations) {
        return Ok(Json(
            read::organizations(&app, &mut tx, &user, params).await?,
        ));
    }
    let org = auth::org_header(&headers)?;
    let actor = auth::actor(&mut tx, &user, org, historical).await?;
    let id = path.map(|Path(id)| id);
    let target = || id.ok_or_else(|| Error::bad("INVALID_UUID"));
    let response = match query {
        Read::Resource(resource) => {
            read::resource(&app, &mut tx, &actor, resource, id, params).await?
        }
        Read::Aging => read::aging(&app, &mut tx, &actor, params).await?,
        Read::Access => membership::access(&actor),
        Read::Audit => read::member_audit(&app, &mut tx, &actor, target()?, params).await?,
        Read::BankMatch => read::bank_match(&mut tx, &actor, target()?).await?,
        Read::DemoReceipt => {
            actor.require(&["admin"])?;
            let receipts: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('event_id',event_id,
                'type',kind,'payload',payload,'aggregate_version',aggregate_version) FROM finance_outbox
                WHERE org_id=$1 AND destination='psi' AND aggregate_id=$2 ORDER BY aggregate_version")
                .bind(actor.org).bind(target()?).fetch_all(&mut *tx).await?;
            json!({"items":receipts})
        }
        Read::Organizations => unreachable!(),
    };
    tx.commit().await?;
    Ok(Json(response))
}

async fn receipt(
    conn: &mut PgConnection,
    actor: &auth::Actor,
    op: Write,
    key: &str,
    hash: &[u8],
) -> Result<Option<Answer>> {
    let record: Option<(Vec<u8>, i32, Value)> = sqlx::query_as(
        "SELECT request_hash,response_status,response FROM finance_command
        WHERE org_id=$1 AND actor_id=$2 AND operation=$3 AND idempotency_key=$4",
    )
    .bind(actor.org)
    .bind(actor.id)
    .bind(op.name)
    .bind(key)
    .fetch_optional(conn)
    .await?;
    record
        .map(|(prior, status, value)| {
            if prior != hash {
                return Err(Error::conflict("IDEMPOTENCY_CONFLICT"));
            }
            Ok((
                StatusCode::from_u16(status as u16)
                    .map_err(|_| Error::unavailable("INVALID_COMMAND_RECEIPT"))?,
                Json(value),
            ))
        })
        .transpose()
}

async fn write_handler(
    State(app): State<App>,
    Extension(op): Extension<Write>,
    path: Option<Path<Uuid>>,
    headers: HeaderMap,
    body: std::result::Result<Json<Value>, JsonRejection>,
) -> Result<Answer> {
    let identity = auth::authenticate(&app, &headers, "finance-api").await?;
    let org = auth::org_header(&headers)?;
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.trim().is_empty() && v.len() <= 128)
        .ok_or_else(|| Error::bad("IDEMPOTENCY_KEY_REQUIRED"))?;
    let Json(mut body) = body.map_err(|_| Error::bad("INVALID_JSON"))?;
    if !body.is_object() {
        return Err(Error::bad("INVALID_JSON"));
    }
    let target = path.map(|Path(id)| id);
    if op.name == "instruction.create"
        && let Some(rows) = body.get_mut("source_items").and_then(Value::as_array_mut)
    {
        rows.sort_by_cached_key(|row| row["item_id"].as_str().unwrap_or("").to_lowercase());
    }
    if matches!(op.name, "member.create" | "member.roles")
        && let Some(roles) = body.get_mut("roles").and_then(Value::as_array_mut)
        && roles.iter().all(Value::is_string)
    {
        roles.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        roles.dedup();
    }
    let hash = auth::digest(&serde_json::to_vec(&json!([target, body])).expect("command JSON"));
    if matches!(op.name, "member.create" | "trade.retry") {
        let mut conn = app.db.acquire().await?;
        let actor = auth::actor(&mut conn, &identity, org, false).await?;
        actor.require(op.roles)?;
        if let Some(replay) = receipt(&mut conn, &actor, op, key, &hash).await? {
            return Ok(replay);
        }
        drop(conn);
        if op.name == "trade.retry" {
            events::verify_retry(&app, org, target.ok_or_else(Error::missing)?, &body).await?;
        } else {
            membership::verify_create(&app, &actor, &body).await?;
        }
    }
    let mut tx = app.db.begin().await?;
    if op.requires_lock() {
        membership::command_lock(&mut tx, org).await?;
    }
    let actor = auth::actor(&mut tx, &identity, org, true).await?;
    actor.require(op.roles)?;
    auth::advisory(
        &mut tx,
        &format!("finance-command:{org}:{}:{}:{key}", actor.id, op.name),
    )
    .await?;
    if let Some(replay) = receipt(&mut tx, &actor, op, key, &hash).await? {
        return Ok(replay);
    }
    let (status, response, subject) =
        match command(&app, &mut tx, &actor, op.name, target, body).await {
            Ok(value) => (op.status, value, None),
            Err(error)
                if op.name == "bank_match.create" && error.details["difference_id"].is_string() =>
            {
                let id = error.details["difference_id"]
                    .as_str()
                    .and_then(|s| Uuid::parse_str(s).ok());
                (error.status, error.body(), id)
            }
            Err(error) => return Err(error),
        };
    if !op.name.starts_with("member.") && op.name != "payee.verify" {
        audit(
            &mut tx,
            org,
            Some(actor.id),
            op.name,
            subject.or_else(|| op.subject(target, &response)),
            response.clone(),
        )
        .await?;
    }
    sqlx::query("INSERT INTO finance_command (org_id,actor_id,operation,idempotency_key,request_hash,response_status,response)
        VALUES ($1,$2,$3,$4,$5,$6,$7)")
        .bind(org).bind(actor.id).bind(op.name).bind(key).bind(hash).bind(i32::from(status.as_u16())).bind(&response)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((status, Json(response)))
}

async fn command(
    app: &App,
    conn: &mut PgConnection,
    actor: &auth::Actor,
    op: &str,
    target: Option<Uuid>,
    body: Value,
) -> Result<Value> {
    let id = || target.ok_or_else(|| Error::bad("INVALID_UUID"));
    match op {
        "settlement.create" => settlement::register(conn, actor, body).await,
        "settlement.review" => settlement::review(conn, actor, id()?, body).await,
        "settlement.reverse" => settlement::request_reversal(conn, actor, id()?, body).await,
        "allocation.offset" => clearing::offset(conn, actor, id()?, body).await,
        "allocation.batch" => clearing::allocate(conn, actor, id()?, body).await,
        "allocation.create" => clearing::direct(conn, actor, body).await,
        "allocation.reverse" => clearing::reverse(conn, actor, id()?, body).await,
        "instruction.create" => funds::create(app, conn, actor, body).await,
        "instruction.approve" => funds::approve(app, conn, actor, id()?, body).await,
        "instruction.reject" => funds::reject(conn, actor, id()?, body).await,
        "instruction.retry" => funds::retry(app, conn, actor, id()?).await,
        "instruction.confirm" => funds::confirm(app, conn, actor, id()?, body).await,
        "bank.create" => accounts::bank_open(conn, actor, body).await,
        "bank.close" => accounts::bank_close(conn, actor, id()?, body).await,
        "bank_opening.create" => accounts::bank_opening_create(conn, actor, body).await,
        "bank_opening.approve" | "bank_opening.post" | "bank_opening.reverse" => {
            accounts::bank_opening_transition(
                conn,
                actor,
                id()?,
                body,
                op.trim_start_matches("bank_opening."),
            )
            .await
        }
        "payee_change.create" => accounts::change_request(conn, actor, body).await,
        "payee_change.approve" | "payee_change.reject" => {
            accounts::change_review(conn, actor, id()?, body, op == "payee_change.approve").await
        }
        "payee.verify" => accounts::verify(conn, actor, id()?, body).await,
        "opening.create" => reconciliation::opening_create(conn, actor, body).await,
        "opening.validate" | "opening.approve" | "opening.post" | "opening.reverse" => {
            reconciliation::opening_transition(
                conn,
                actor,
                id()?,
                body,
                op.trim_start_matches("opening."),
            )
            .await
        }
        "fee.create" => reconciliation::fee(conn, actor, body).await,
        "bank_match.create" => reconciliation::match_bank(conn, actor, body).await,
        "difference.create" => reconciliation::record(conn, actor, body).await,
        "difference.resolve" => reconciliation::resolve(conn, actor, id()?, body).await,
        "member.create" => membership::create(conn, actor, body).await,
        "member.roles" | "member.status" => membership::update(conn, actor, id()?, op, body).await,
        "member.target_ref" => membership::target_ref(conn, actor, id()?).await,
        "trade.retry" => events::retry(conn, actor, id()?, body).await,
        "simulation.hold" => events::demo_hold(conn, actor, body).await,
        _ => Err(Error::missing()),
    }
}
