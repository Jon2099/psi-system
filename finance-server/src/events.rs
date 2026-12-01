mod receipt;
mod replacement;
use crate::{
    App, audit,
    auth::{Actor, advisory, digest},
    clearing, directory,
    error::{Error, Result, minor, nonempty, parse},
    integration, missing, psi, reversal,
};
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::{
    collections::{BTreeSet, HashSet},
    net::SocketAddr,
    time::Duration,
};
use tonic::{Request, Response, Status, transport::ServerTlsConfig};
use uuid::Uuid;
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

#[derive(Clone, Deserialize, Serialize)]
pub struct Envelope {
    event_id: Uuid,
    #[serde(rename = "type")]
    kind: String,
    org_id: Uuid,
    aggregate_id: Uuid,
    aggregate_version: i64,
    occurred_at: DateTime<Utc>,
    correlation_id: String,
    payload: Value,
}

#[derive(Deserialize)]
struct Trade {
    posting_id: Uuid,
    doc_id: Uuid,
    trade_type: String,
    #[serde(default)]
    entry_type: Option<String>,
    partner_id: Uuid,
    currency: String,
    due_on: Option<NaiveDate>,
    hold_id: Option<Uuid>,
    #[serde(default)]
    supersedes_posting_id: Option<Uuid>,
    supersedes_version: Option<i64>,
    supersedes_rejection_id: Option<Uuid>,
    lines: Vec<TradeLine>,
}
#[derive(Deserialize)]
struct TradeLine {
    line_id: Uuid,
    order_line_id: Uuid,
    original_line_id: Option<Uuid>,
    amount_minor: String,
    cost_minor: String,
}

fn valid_envelope(envelope: &Envelope) -> Result<Trade> {
    let Envelope {
        event_id,
        org_id,
        aggregate_id,
        aggregate_version,
        kind,
        correlation_id,
        payload,
        ..
    } = envelope;
    if event_id.is_nil()
        || org_id.is_nil()
        || aggregate_id.is_nil()
        || *aggregate_version <= 0
        || kind != "TradePosted.v1"
        || !payload.is_object()
    {
        return Err(Error::bad("INVALID_EVENT"));
    }
    nonempty(correlation_id, 128).map_err(|_| Error::bad("INVALID_EVENT"))?;
    let trade: Trade = parse(payload.clone())?;
    if trade.posting_id != *aggregate_id {
        return Err(Error::bad("INVALID_EVENT"));
    }
    Ok(trade)
}

pub async fn outbox(
    conn: &mut PgConnection,
    org: Uuid,
    dest: &str,
    aggregate: Uuid,
    version: i64,
    kind: &str,
    payload: &Value,
) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO finance_outbox (org_id,event_id,destination,aggregate_id,aggregate_version,kind,payload)
        VALUES ($1,$2,$3,$4,$5,$6,$7)")
        .bind(org).bind(id).bind(dest).bind(aggregate).bind(version).bind(kind).bind(payload).execute(conn).await?;
    Ok(id)
}

async fn deliver(conn: &mut PgConnection, envelope: &Envelope) -> Result<bool> {
    let trade = valid_envelope(envelope)?;
    replacement::lock(conn, envelope, &trade).await?;
    let envelope_json = json!(envelope);
    let result = sqlx::query(
        "INSERT INTO finance_inbox
        (producer,event_id,org_id,aggregate_id,aggregate_version,envelope,envelope_digest)
        VALUES ('psi',$1,$2,$3,$4,$5,sha256(convert_to(($5::jsonb)::text,'UTF8')))
        ON CONFLICT DO NOTHING",
    )
    .bind(envelope.event_id)
    .bind(envelope.org_id)
    .bind(envelope.aggregate_id)
    .bind(envelope.aggregate_version)
    .bind(&envelope_json)
    .execute(&mut *conn)
    .await?;
    if result.rows_affected() == 1 {
        replacement::register(conn, envelope, &trade).await?;
        return Ok(true);
    }
    let same: Option<bool> = sqlx::query_scalar(
        "SELECT CASE WHEN envelope IS NOT NULL THEN envelope=$2
        ELSE envelope_digest=sha256(convert_to(($2::jsonb)::text,'UTF8')) END
        FROM finance_inbox WHERE producer='psi' AND event_id=$1",
    )
    .bind(envelope.event_id)
    .bind(&envelope_json)
    .fetch_optional(&mut *conn)
    .await?;
    if same == Some(true) {
        return Ok(true);
    }
    audit(
        conn,
        envelope.org_id,
        None,
        "inbox.conflict",
        Some(envelope.event_id),
        json!({"producer":"psi","aggregate_id":envelope.aggregate_id}),
    )
    .await?;
    Ok(false)
}

pub async fn demo_deliver(app: &App, actor: &Actor, body: Value) -> Result<Value> {
    if !app.simulation || app.account.is_some() {
        return Err(Error::missing());
    }
    let envelope: Envelope = parse(body)?;
    if envelope.org_id != actor.org {
        return Err(Error::forbidden());
    }
    let mut tx = app.db.begin().await?;
    let accepted = deliver(&mut tx, &envelope).await?;
    tx.commit().await?;
    if !accepted {
        return Err(Error::conflict("EVENT_CONFLICT"));
    }
    Ok(json!({"event_id":envelope.event_id}))
}

pub async fn verify_retry(app: &App, org: Uuid, posting: Uuid, body: &Value) -> Result<()> {
    let new: Envelope = parse(body.clone())?;
    valid_envelope(&new)?;
    if new.org_id != org || new.aggregate_id != posting || new.aggregate_version < 2 {
        return Err(Error::invalid("EVENT_SCOPE_MISMATCH"));
    }
    let channel = app
        .psi
        .as_ref()
        .ok_or_else(|| Error::unavailable("EVENT_REGISTRY_UNAVAILABLE"))?;
    let mut request = Request::new(psi::VerifyTradeEventRequest {
        org_id: org.to_string(),
        posting_id: posting.to_string(),
        aggregate_version: new.aggregate_version,
        event_id: new.event_id.to_string(),
        envelope_json: serde_json::to_vec(&new).expect("serializable event"),
    });
    request.set_timeout(Duration::from_secs(5));
    let proof = psi::trade_event_registry_service_client::TradeEventRegistryServiceClient::new(
        channel.clone(),
    )
    .verify(request)
    .await
    .map_err(|_| Error::unavailable("EVENT_REGISTRY_UNAVAILABLE"))?
    .into_inner();
    if !proof.registered {
        return Err(Error::conflict("TRADE_EVENT_NOT_REGISTERED"));
    }
    Ok(())
}

pub async fn retry(
    conn: &mut PgConnection,
    actor: &Actor,
    posting: Uuid,
    body: Value,
) -> Result<Value> {
    let new: Envelope = parse(body)?;
    if new.aggregate_id != posting || new.org_id != actor.org {
        return Err(Error::invalid("EVENT_SCOPE_MISMATCH"));
    }
    let previous:Option<Uuid>=sqlx::query_scalar("SELECT event_id FROM finance_outbox
        WHERE org_id=$1 AND destination='psi' AND aggregate_id=$2 AND aggregate_version=$3 AND kind='FinanceEntryRejected.v1'")
        .bind(actor.org).bind(posting).bind(new.aggregate_version.checked_sub(1).ok_or_else(||Error::invalid("INVALID_EVENT"))?)
        .fetch_optional(&mut *conn).await?;
    if previous.is_none() || new.payload["rejected_event_id"] != json!(previous) {
        return Err(Error::conflict("TRADE_POSTING_NOT_RETRYABLE"));
    }
    if !deliver(conn, &new).await? {
        return Err(Error::conflict("EVENT_CONFLICT"));
    }
    Ok(
        json!({"event_id":new.event_id,"posting_id":posting,"aggregate_version":new.aggregate_version}),
    )
}

async fn originals(
    conn: &mut PgConnection,
    org: Uuid,
    ids: &[Uuid],
) -> Result<Option<Vec<(Uuid, Uuid, String)>>> {
    let found: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT line_id,id,entry_type FROM open_item
        WHERE org_id=$1 AND source_system='psi' AND line_id=ANY($2) ORDER BY line_id",
    )
    .bind(org)
    .bind(ids)
    .fetch_all(conn)
    .await?;
    let distinct = ids.iter().copied().collect::<BTreeSet<_>>();
    Ok((found.len() == distinct.len()).then_some(found))
}

async fn process_trade(conn: &mut PgConnection, env: &Envelope, data: Trade) -> Result<Value> {
    let validate = || Error::invalid("TRADE_INVALID");
    let ty = data.trade_type.as_str();
    if !matches!(
        ty,
        "shipment" | "receipt" | "sales_return" | "purchase_return" | "reversal" | "transfer"
    ) || data.currency != "CNY"
        || data.partner_id.is_nil()
        || !(1..=1000).contains(&data.lines.len())
        || data.entry_type.as_deref().is_some_and(|kind| kind != ty)
        || (ty == "reversal") != data.hold_id.is_some()
    {
        return Err(validate());
    }
    replacement::check_booking(conn, env, &data).await?;
    let mut line_ids = HashSet::new();
    let mut original_ids = Vec::new();
    for line in &data.lines {
        if line.line_id.is_nil() || line.order_line_id.is_nil() || !line_ids.insert(line.line_id) {
            return Err(validate());
        }
        minor(&line.amount_minor, 0)?;
        minor(&line.cost_minor, 0)?;
        match (ty, line.original_line_id) {
            ("sales_return" | "purchase_return" | "reversal", Some(id)) if !id.is_nil() => {
                original_ids.push(id)
            }
            ("shipment" | "receipt" | "transfer", None) => (),
            _ => return Err(validate()),
        }
    }
    if ty == "transfer" {
        return Ok(json!([]));
    }
    let duplicate: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM open_item
        WHERE org_id=$1 AND source_system='psi' AND (posting_id=$2 OR line_id=ANY($3)))",
    )
    .bind(env.org_id)
    .bind(data.posting_id)
    .bind(line_ids.into_iter().collect::<Vec<_>>())
    .fetch_one(&mut *conn)
    .await?;
    if duplicate {
        return Err(Error::invalid("TRADE_ALREADY_POSTED"));
    }
    let hold = if let Some(hold_id) = data.hold_id {
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM reversal_hold WHERE org_id=$1 AND id=$2 FOR UPDATE",
        )
        .bind(env.org_id)
        .bind(hold_id)
        .fetch_optional(&mut *conn)
        .await?;
        if status.as_deref() != Some("held") {
            return Err(Error::invalid("REVERSAL_HOLD_INVALID"));
        }
        Some(hold_id)
    } else {
        None
    };
    let found = originals(conn, env.org_id, &original_ids)
        .await?
        .ok_or_else(|| Error::unavailable("TRADE_ORIGINAL_PENDING"))?;
    let items_ids = found.iter().map(|(_, id, _)| *id).collect::<Vec<_>>();
    let items = clearing::lock(conn, env.org_id, &items_ids).await?;
    if let Some(hold) = hold {
        let held: Vec<Uuid> = sqlx::query_scalar("SELECT item_id FROM reversal_hold_line WHERE org_id=$1 AND hold_id=$2 AND active ORDER BY item_id")
            .bind(env.org_id).bind(hold).fetch_all(&mut *conn).await?;
        let expected = items.keys().copied().collect::<Vec<_>>();
        if held != expected || original_ids.len() != expected.len() {
            return Err(Error::invalid("REVERSAL_HOLD_MISMATCH"));
        }
    }
    let mut receipts = Vec::with_capacity(data.lines.len());
    for line in data.lines {
        let original = line
            .original_line_id
            .and_then(|id| found.iter().find(|(line, _, _)| *line == id));
        let amount = minor(&line.amount_minor, 0)?;
        let (book, side) = match (ty, original) {
            ("shipment", _) => ("customer", "debit"),
            ("receipt", _) => ("supplier", "credit"),
            ("sales_return", Some((_, _, kind))) if kind == "shipment" => ("customer", "credit"),
            ("purchase_return", Some((_, _, kind))) if kind == "receipt" => ("supplier", "debit"),
            ("reversal", Some((_, id, kind))) if kind != "reversal" => {
                let prior = &items[id];
                if prior.amount_minor != amount || prior.applied_minor != 0 || prior.held_minor != 0
                {
                    return Err(Error::invalid("REVERSAL_AMOUNT_MISMATCH"));
                }
                (prior.book.as_str(), clearing::opposite(&prior.side))
            }
            _ => return Err(validate()),
        };
        if let Some((_, id, _)) = original {
            let prior = &items[id];
            if prior.partner_id != data.partner_id
                || prior.currency != data.currency
                || prior.book != book
            {
                return Err(Error::invalid("TRADE_ORIGINAL_MISMATCH"));
            }
            if hold.is_none() {
                let already_reversed: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM open_item
                    WHERE org_id=$1 AND original_item_id=$2 AND entry_type='reversal')",
                )
                .bind(env.org_id)
                .bind(id)
                .fetch_one(&mut *conn)
                .await?;
                if already_reversed {
                    return Err(Error::invalid("TRADE_ORIGINAL_REVERSED"));
                }
            }
        }
        let item = clearing::new_item(data.partner_id, "trade", book, side, amount);
        clearing::insert(conn, env.org_id, &item).await?;
        let booked: DateTime<Utc> =
            sqlx::query_scalar("SELECT booked_at FROM clearing_item WHERE org_id=$1 AND id=$2")
                .bind(env.org_id)
                .bind(item.id)
                .fetch_one(&mut *conn)
                .await?;
        sqlx::query("INSERT INTO open_item (org_id,id,source_system,posting_id,doc_id,line_id,order_line_id,entry_type,original_item_id,due_on,cost_minor)
            VALUES ($1,$2,'psi',$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(env.org_id).bind(item.id).bind(data.posting_id).bind(data.doc_id).bind(line.line_id)
            .bind(line.order_line_id).bind(ty).bind(original.map(|(_,id,_)|id)).bind(data.due_on).bind(minor(&line.cost_minor,0)?)
            .execute(&mut *conn).await?;
        if ty == "reversal"
            && amount > 0
            && let Some((_, id, _)) = original
        {
            let (debit, credit) = clearing::ordered(&item, &items[id]);
            clearing::apply(
                conn,
                env.org_id,
                None,
                clearing::Pair {
                    debit,
                    credit,
                    amount,
                    reverses: None,
                    reason: Some("trade reversal"),
                },
            )
            .await?;
        }
        receipts.push(
            json!({"line_id":line.line_id,"entry_id":item.id,"amount_minor":amount.to_string(),
            "currency":item.currency,"entry_type":ty,"booked_at":booked}),
        );
    }
    if let Some(hold) = hold {
        sqlx::query("UPDATE reversal_hold SET status='consumed' WHERE org_id=$1 AND id=$2")
            .bind(env.org_id)
            .bind(hold)
            .execute(&mut *conn)
            .await?;
        sqlx::query("UPDATE reversal_hold_line SET active=false WHERE org_id=$1 AND hold_id=$2")
            .bind(env.org_id)
            .bind(hold)
            .execute(&mut *conn)
            .await?;
    }
    Ok(json!(receipts))
}

async fn work_inbox(pool: &PgPool) -> Result<bool> {
    let lease = Uuid::now_v7();
    let claimed: Option<(Uuid,Uuid,Value,i32)> = sqlx::query_as("WITH next AS (
        SELECT e.producer,e.event_id FROM finance_inbox e LEFT JOIN finance_inbox_progress p
          ON p.producer=e.producer AND p.org_id=e.org_id AND p.aggregate_id=e.aggregate_id
        WHERE e.status='pending' AND e.next_attempt_at<=now() AND (e.lease_until IS NULL OR e.lease_until<=now())
            AND e.aggregate_version=coalesce(p.applied_version,0)+1
        ORDER BY e.next_attempt_at,e.event_id LIMIT 1 FOR UPDATE OF e SKIP LOCKED
    ) UPDATE finance_inbox e SET attempts=e.attempts+1,lease_id=$1,lease_until=now()+interval '30 seconds'
          FROM next WHERE e.producer=next.producer AND e.event_id=next.event_id
          RETURNING e.event_id,e.org_id,e.envelope,e.attempts")
        .bind(lease).fetch_optional(pool).await?;
    let Some((id, org, payload, attempts)) = claimed else {
        return Ok(false);
    };
    let env: Envelope = parse(payload)?;
    let mut tx = pool.begin().await?;
    let owned: Option<Uuid> = sqlx::query_scalar("SELECT event_id FROM finance_inbox
        WHERE producer='psi' AND event_id=$1 AND lease_id=$2 AND status='pending' AND lease_until>now() FOR UPDATE")
        .bind(id).bind(lease).fetch_optional(&mut *tx).await?;
    if owned.is_none() {
        return Ok(false);
    }
    let data = parse(env.payload.clone());
    // Malformed queued business payloads still receive their normal terminal rejection.
    if let Ok(trade) = &data {
        replacement::lock(&mut tx, &env, trade).await?;
    } else {
        advisory(&mut tx, &format!("trade:{org}:{}", env.aggregate_id)).await?;
    }
    sqlx::query("SAVEPOINT trade_posting")
        .execute(&mut *tx)
        .await?;
    let result = match data {
        Ok(trade) => process_trade(&mut tx, &env, trade).await,
        Err(err) => Err(err),
    };
    let (kind, mut body) = match result {
        Ok(entries) => ("FinanceEntryPosted.v1", json!({"entries":entries})),
        Err(err) if err.status.is_client_error() => {
            sqlx::query("ROLLBACK TO SAVEPOINT trade_posting")
                .execute(&mut *tx)
                .await?;
            (
                "FinanceEntryRejected.v1",
                json!({"line_id":null,"code":err.code,"message":err.code,"rejected_at":Utc::now()}),
            )
        }
        Err(err) => {
            sqlx::query("ROLLBACK TO SAVEPOINT trade_posting")
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE finance_inbox SET
                status=CASE WHEN $3 THEN 'dead' ELSE 'pending' END,
                dead_at=CASE WHEN $3 THEN now() END,dead_reason=CASE WHEN $3 THEN $4 END,
                lease_id=NULL,lease_until=NULL,next_attempt_at=now()+make_interval(secs=>$5)
                WHERE producer='psi' AND event_id=$1 AND lease_id=$2",
            )
            .bind(id)
            .bind(lease)
            .bind(attempts >= 16)
            .bind(err.code)
            .bind(f64::from(1 << attempts.min(8)))
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(true);
        }
    };
    body["posting_id"] = json!(env.aggregate_id);
    body["aggregate_version"] = json!(env.aggregate_version);
    body["correlation_id"] = json!(env.correlation_id);
    outbox(
        &mut tx,
        org,
        "psi",
        env.aggregate_id,
        env.aggregate_version,
        kind,
        &body,
    )
    .await?;
    sqlx::query("INSERT INTO finance_inbox_progress (producer,org_id,aggregate_id,applied_version) VALUES ('psi',$1,$2,$3)
        ON CONFLICT (producer,org_id,aggregate_id) DO UPDATE SET applied_version=excluded.applied_version
        WHERE finance_inbox_progress.applied_version=excluded.applied_version-1")
        .bind(org).bind(env.aggregate_id).bind(env.aggregate_version).execute(&mut *tx).await?;
    sqlx::query("UPDATE finance_inbox SET status='applied',applied_at=clock_timestamp(),lease_id=NULL,lease_until=NULL WHERE producer='psi' AND event_id=$1 AND lease_id=$2")
        .bind(id).bind(lease).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(true)
}

#[derive(sqlx::FromRow)]
struct Outgoing {
    org_id: Uuid,
    event_id: Uuid,
    aggregate_id: Uuid,
    aggregate_version: i64,
    kind: String,
    payload: Value,
    occurred_at: DateTime<Utc>,
    attempts: i32,
}
async fn work_outbox(app: &App) -> Result<bool> {
    let Some(channel) = &app.psi else {
        return Ok(false);
    };
    let lease = Uuid::now_v7();
    let row: Option<Outgoing> = sqlx::query_as("WITH next AS (
        SELECT o.org_id,o.event_id FROM finance_outbox o
        WHERE o.destination='psi' AND o.delivered_at IS NULL AND o.next_attempt_at<=now()
          AND (o.lease_until IS NULL OR o.lease_until<=now())
          AND NOT EXISTS(SELECT 1 FROM finance_outbox p WHERE p.org_id=o.org_id AND p.destination='psi'
            AND p.aggregate_id=o.aggregate_id AND p.aggregate_version<o.aggregate_version AND p.delivered_at IS NULL)
        ORDER BY o.next_attempt_at,o.event_id LIMIT 1 FOR UPDATE OF o SKIP LOCKED
    ) UPDATE finance_outbox o SET lease_id=$1,lease_until=now()+interval '30 seconds',attempts=o.attempts+1
        FROM next WHERE o.org_id=next.org_id AND o.event_id=next.event_id RETURNING o.*")
        .bind(lease).fetch_optional(&app.db).await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let mut request = Request::new(integration::EventEnvelope {
        event_id: row.event_id.to_string(),
        r#type: row.kind,
        producer: "finance".into(),
        org_id: row.org_id.to_string(),
        aggregate_id: row.aggregate_id.to_string(),
        aggregate_version: row.aggregate_version,
        occurred_at: row.occurred_at.to_rfc3339(),
        correlation_id: row.payload["correlation_id"]
            .as_str()
            .unwrap_or_default()
            .into(),
        payload_json: serde_json::to_vec(&row.payload).expect("JSON value"),
    });
    request.set_timeout(Duration::from_secs(5));
    let confirmed = integration::event_inbox_client::EventInboxClient::new(channel.clone())
        .deliver(request)
        .await
        .is_ok_and(|response| response.into_inner().event_id == row.event_id.to_string());
    sqlx::query(
        "UPDATE finance_outbox SET lease_id=NULL,lease_until=NULL,
        delivered_at=CASE WHEN $4 THEN now() END,next_attempt_at=now()+make_interval(secs=>$5)
        WHERE org_id=$1 AND event_id=$2 AND lease_id=$3",
    )
    .bind(row.org_id)
    .bind(row.event_id)
    .bind(lease)
    .bind(confirmed)
    .bind(f64::from(1 << row.attempts.min(8)))
    .execute(&app.db)
    .await?;
    Ok(true)
}

pub async fn run_worker(app: App) {
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    let mut expiry = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let (incoming, funds, outgoing) = tokio::join!(work_inbox(&app.db),crate::funds::work(&app),work_outbox(&app));
                for result in [incoming,funds,outgoing] {
                    if let Err(err) = result { tracing::warn!(code=err.code,"finance worker operation delayed"); }
                }
            }
            _ = expiry.tick() => {
                if let Err(err) = trade_scan::expire(&app.db).await {
                    tracing::warn!(%err,"trade scan expiry delayed");
                }
                if let Err(err) = expire_holds(&app).await { tracing::warn!(code=err.code,"finance hold expiry scan delayed"); }
            }
        }
    }
}

async fn acquire(
    conn: &mut PgConnection,
    org: Uuid,
    request: Uuid,
    lines: &[Uuid],
) -> Result<Value> {
    if !(1..=1000).contains(&lines.len()) {
        return Err(Error::invalid("INVALID_ITEMS"));
    }
    let sorted = lines.iter().copied().collect::<BTreeSet<_>>();
    if sorted.len() != lines.len() || sorted.contains(&Uuid::nil()) {
        return Err(Error::invalid("INVALID_ITEMS"));
    }
    let hash = digest(&serde_json::to_vec(&sorted).expect("UUIDs are serializable"));
    advisory(conn, &format!("reversal:{org}:{request}")).await?;
    let prior: Option<(Uuid, Vec<u8>, String)> = sqlx::query_as(
        "SELECT id,request_hash,status FROM reversal_hold WHERE org_id=$1 AND request_id=$2",
    )
    .bind(org)
    .bind(request)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((id, old, status)) = prior {
        if old != hash {
            return Err(Error::conflict("IDEMPOTENCY_CONFLICT"));
        }
        return Ok(json!({"hold_id":id,"status":status}));
    }
    let original = missing(originals(conn, org, lines).await?)?;
    let ids = original.iter().map(|(_, id, _)| *id).collect::<Vec<_>>();
    let items = clearing::lock(conn, org, &ids).await?;
    clearing::unfrozen(conn, org, &ids).await?;
    if items
        .values()
        .any(|item| item.applied_minor > 0 || item.held_minor > 0)
    {
        return Err(Error::conflict("REVERSAL_ITEM_IN_USE"));
    }
    let reversed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM open_item
        WHERE org_id=$1 AND (original_item_id=ANY($2) OR id=ANY($2)) AND entry_type='reversal')",
    )
    .bind(org)
    .bind(&ids)
    .fetch_one(&mut *conn)
    .await?;
    if reversed {
        return Err(Error::conflict("TRADE_ALREADY_REVERSED"));
    }
    let hold = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO reversal_hold (org_id,id,request_id,request_hash) VALUES ($1,$2,$3,$4)",
    )
    .bind(org)
    .bind(hold)
    .bind(request)
    .bind(hash)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO reversal_hold_line (org_id,hold_id,item_id) SELECT $1,$2,unnest($3::uuid[])",
    )
    .bind(org)
    .bind(hold)
    .bind(ids)
    .execute(conn)
    .await?;
    Ok(json!({"hold_id":hold,"status":"held"}))
}

async fn release(
    app: &App,
    org: Uuid,
    req: Uuid,
    hold: Uuid,
    reason: &str,
    expired: bool,
) -> Result<Value> {
    let (hash, status): (Vec<u8>, String) = missing(
        sqlx::query_as(
            "SELECT request_hash,status FROM reversal_hold
        WHERE org_id=$1 AND id=$2 AND request_id=$3",
        )
        .bind(org)
        .bind(hold)
        .bind(req)
        .fetch_optional(&app.db)
        .await?,
    )?;
    if matches!(status.as_str(), "released" | "expired") {
        return Ok(json!({"hold_id":hold,"status":status}));
    }
    if status != "held" {
        return Err(Error::conflict("REVERSAL_HOLD_CONSUMED"));
    }
    let channel = app
        .psi
        .as_ref()
        .ok_or_else(|| Error::unavailable("REVERSAL_STATUS_UNAVAILABLE"))?;
    let result =
        psi::reversal_status_service_client::ReversalStatusServiceClient::new(channel.clone())
            .get(psi::ReversalStatusRequest {
                org_id: org.to_string(),
                request_id: req.to_string(),
            })
            .await
            .map_err(|_| Error::unavailable("REVERSAL_STATUS_UNAVAILABLE"))?
            .into_inner();
    if result.org_id != org.to_string()
        || result.request_id != req.to_string()
        || result.hold_id != hold.to_string()
        || result.source_hash != hash
        || !matches!(result.status.as_str(), "cancelling" | "cancelled")
    {
        return Err(Error::conflict("REVERSAL_CANCEL_NOT_CONFIRMED"));
    }
    let next = if expired { "expired" } else { "released" };
    let mut tx = app.db.begin().await?;
    let status: String =
        sqlx::query_scalar("SELECT status FROM reversal_hold WHERE org_id=$1 AND id=$2 FOR UPDATE")
            .bind(org)
            .bind(hold)
            .fetch_one(&mut *tx)
            .await?;
    if matches!(status.as_str(), "released" | "expired") {
        return Ok(json!({"hold_id":hold,"status":status}));
    }
    if status != "held" {
        return Err(Error::conflict("REVERSAL_HOLD_CONSUMED"));
    }
    sqlx::query("UPDATE reversal_hold SET status=$3,released_by=$4,released_at=clock_timestamp(),release_reason=$5
        WHERE org_id=$1 AND id=$2").bind(org).bind(hold).bind(next)
        .bind(if expired {"finance-worker"} else {"psi-server"}).bind(reason).execute(&mut *tx).await?;
    sqlx::query("UPDATE reversal_hold_line SET active=false WHERE org_id=$1 AND hold_id=$2")
        .bind(org)
        .bind(hold)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(json!({"hold_id":hold,"status":next}))
}

async fn expire_holds(app: &App) -> Result<()> {
    if app.psi.is_none() {
        return Ok(());
    }
    let due: Vec<(Uuid,Uuid,Uuid)> = sqlx::query_as("SELECT org_id,request_id,id FROM reversal_hold
        WHERE status='held' AND expires_at<=now() AND next_check_at<=now() ORDER BY next_check_at,expires_at,id LIMIT 20")
        .fetch_all(&app.db).await?;
    for (org, req, hold) in due {
        if let Err(err) = release(
            app,
            org,
            req,
            hold,
            "confirmed PSI cancellation after expiration",
            true,
        )
        .await
        {
            tracing::warn!(%org,%hold,code=err.code,"expired reversal hold remains held");
            sqlx::query("UPDATE reversal_hold SET next_check_at=now()+interval '10 minutes' WHERE org_id=$1 AND id=$2")
                .bind(org).bind(hold).execute(&app.db).await?;
        }
    }
    Ok(())
}

#[derive(Clone)]
struct Rpc {
    app: App,
    orgs: HashSet<Uuid>,
}

#[allow(clippy::result_large_err)]
pub(crate) fn workload_identity(leaf: &[u8]) -> std::result::Result<&str, Status> {
    let (_, cert) =
        parse_x509_certificate(leaf).map_err(|_| Status::unauthenticated("INVALID_CERTIFICATE"))?;
    let names = cert
        .subject_alternative_name()
        .map_err(|_| Status::unauthenticated("INVALID_CERTIFICATE"))?
        .ok_or_else(|| Status::permission_denied("WORKLOAD_NOT_ALLOWED"))?;
    let mut uris = names
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::URI(uri) => Some(*uri),
            _ => None,
        });
    uris.next()
        .filter(|_| uris.next().is_none())
        .and_then(|uri| uri.strip_prefix("spiffe://psi.local/"))
        .ok_or_else(|| Status::permission_denied("WORKLOAD_NOT_ALLOWED"))
}

pub(crate) fn require_peer<T>(
    request: &Request<T>,
    identities: &[&str],
) -> std::result::Result<(), Status> {
    let certificates = request
        .peer_certs()
        .ok_or_else(|| Status::unauthenticated("CERTIFICATE_REQUIRED"))?;
    let leaf = certificates
        .first()
        .ok_or_else(|| Status::unauthenticated("CERTIFICATE_REQUIRED"))?;
    let peer = workload_identity(leaf.as_ref())?;
    if !identities.contains(&peer) {
        return Err(Status::permission_denied("WORKLOAD_NOT_ALLOWED"));
    }
    Ok(())
}

#[cfg(test)]
mod workload_tests {
    use super::workload_identity;
    use rcgen::{CertificateParams, KeyPair, SanType};

    #[test]
    fn a_workload_certificate_identifies_exactly_one_uri() {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec!["localhost".into()]).unwrap();
        let cert = params.self_signed(&key).unwrap();
        assert!(workload_identity(cert.der()).is_err());
        params.subject_alt_names.push(SanType::URI(
            "spiffe://psi.local/agent-gateway".try_into().unwrap(),
        ));
        let cert = params.self_signed(&key).unwrap();
        assert_eq!(workload_identity(cert.der()).unwrap(), "agent-gateway");
        params
            .subject_alt_names
            .push(SanType::URI("spiffe://psi.local/other".try_into().unwrap()));
        let cert = params.self_signed(&key).unwrap();
        assert!(workload_identity(cert.der()).is_err());
    }
}

impl Rpc {
    fn check_scope(&self, org: Uuid) -> std::result::Result<(), Status> {
        if !self.orgs.contains(&org) {
            return Err(Status::permission_denied("ORG_NOT_ALLOWED"));
        }
        Ok(())
    }
}

#[allow(clippy::result_large_err)]
fn rpc_id(id: &str) -> std::result::Result<Uuid, Status> {
    Uuid::parse_str(id)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| Status::invalid_argument("INVALID_UUID"))
}
fn as_status(error: Error) -> Status {
    match error.status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            Status::invalid_argument(error.code)
        }
        StatusCode::NOT_FOUND => Status::not_found(error.code),
        StatusCode::FORBIDDEN => Status::permission_denied(error.code),
        StatusCode::CONFLICT if error.code == "IDEMPOTENCY_CONFLICT" => {
            Status::already_exists(error.code)
        }
        StatusCode::CONFLICT => Status::failed_precondition(error.code),
        _ => Status::unavailable(error.code),
    }
}
fn hold_response(value: Value) -> Response<reversal::HoldResponse> {
    Response::new(reversal::HoldResponse {
        hold_id: value["hold_id"].as_str().unwrap_or_default().into(),
        status: value["status"].as_str().unwrap_or_default().into(),
    })
}

#[tonic::async_trait]
impl integration::event_inbox_server::EventInbox for Rpc {
    async fn deliver(
        &self,
        request: Request<integration::EventEnvelope>,
    ) -> std::result::Result<Response<integration::DeliveryReceipt>, Status> {
        require_peer(&request, &["psi-server"])?;
        let req = request.into_inner();
        let org = rpc_id(&req.org_id)?;
        self.check_scope(org)?;
        if req.producer != "psi" {
            return Err(Status::permission_denied("PRODUCER_NOT_ALLOWED"));
        }
        let env = Envelope {
            event_id: rpc_id(&req.event_id)?,
            kind: req.r#type,
            org_id: org,
            aggregate_id: rpc_id(&req.aggregate_id)?,
            aggregate_version: req.aggregate_version,
            occurred_at: req
                .occurred_at
                .parse()
                .map_err(|_| Status::invalid_argument("INVALID_OCCURRED_AT"))?,
            correlation_id: req.correlation_id,
            payload: serde_json::from_slice(&req.payload_json)
                .map_err(|_| Status::invalid_argument("INVALID_PAYLOAD"))?,
        };
        let mut tx = self.app.db.begin().await.map_err(|e| as_status(e.into()))?;
        let accepted = deliver(&mut tx, &env).await.map_err(as_status)?;
        tx.commit().await.map_err(|e| as_status(e.into()))?;
        if !accepted {
            return Err(Status::already_exists("EVENT_CONFLICT"));
        }
        Ok(Response::new(integration::DeliveryReceipt {
            event_id: env.event_id.to_string(),
        }))
    }
}
#[tonic::async_trait]
impl reversal::reversal_hold_service_server::ReversalHoldService for Rpc {
    async fn acquire(
        &self,
        request: Request<reversal::AcquireRequest>,
    ) -> std::result::Result<Response<reversal::HoldResponse>, Status> {
        require_peer(&request, &["psi-server"])?;
        let req = request.into_inner();
        let org = rpc_id(&req.org_id)?;
        self.check_scope(org)?;
        let request = rpc_id(&req.request_id)?;
        let mut lines = Vec::with_capacity(req.original_line_ids.len());
        for id in req.original_line_ids {
            lines.push(rpc_id(&id)?);
        }
        let mut tx = self.app.db.begin().await.map_err(|e| as_status(e.into()))?;
        let result = acquire(&mut tx, org, request, &lines)
            .await
            .map_err(as_status)?;
        tx.commit().await.map_err(|e| as_status(e.into()))?;
        Ok(hold_response(result))
    }
    async fn release(
        &self,
        request: Request<reversal::ReleaseRequest>,
    ) -> std::result::Result<Response<reversal::HoldResponse>, Status> {
        require_peer(&request, &["psi-server"])?;
        let req = request.into_inner();
        let org = rpc_id(&req.org_id)?;
        self.check_scope(org)?;
        let reason = nonempty(&req.reason, 500).map_err(as_status)?;
        release(
            &self.app,
            org,
            rpc_id(&req.request_id)?,
            rpc_id(&req.hold_id)?,
            reason,
            false,
        )
        .await
        .map(hold_response)
        .map_err(as_status)
    }
}
#[tonic::async_trait]
impl directory::member_scope_service_server::MemberScopeService for Rpc {
    async fn validate_target_ref(
        &self,
        request: Request<directory::ValidateTargetRefRequest>,
    ) -> std::result::Result<Response<directory::ValidateTargetRefResponse>, Status> {
        require_peer(&request, &["account-server"])?;
        let response = crate::membership::validate_ref(&self.app, request.into_inner())
            .await
            .map_err(as_status)?;
        Ok(Response::new(response))
    }
}

pub async fn run_grpc(
    app: App,
    address: SocketAddr,
    tls: ServerTlsConfig,
    orgs: HashSet<Uuid>,
) -> anyhow::Result<()> {
    let rpc = Rpc { app, orgs };
    tonic::transport::Server::builder()
        .tls_config(tls)?
        .add_service(integration::event_inbox_server::EventInboxServer::new(
            rpc.clone(),
        ))
        .add_service(
            reversal::reversal_hold_service_server::ReversalHoldServiceServer::new(rpc.clone()),
        )
        .add_service(
            reversal::trade_reconciliation_service_server::TradeReconciliationServiceServer::new(
                rpc.clone(),
            ),
        )
        .add_service(directory::member_scope_service_server::MemberScopeServiceServer::new(rpc))
        .serve(address)
        .await?;
    Ok(())
}

pub async fn demo_hold(conn: &mut PgConnection, actor: &Actor, body: Value) -> Result<Value> {
    #[derive(Deserialize)]
    struct DemoHold {
        request_id: Uuid,
        original_line_ids: Vec<Uuid>,
    }
    let req: DemoHold = parse(body)?;
    acquire(conn, actor.org, req.request_id, &req.original_line_ids).await
}
