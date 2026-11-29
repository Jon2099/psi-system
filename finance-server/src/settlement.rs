use crate::{
    auth::{Actor, digest},
    clearing,
    error::{Error, Result, check_version, minor, nonempty, parse},
    missing,
};
use chrono::{NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub fn fund_side(book: &str, direction: &str) -> Result<&'static str> {
    match (book, direction) {
        ("customer", "in") | ("supplier", "in") => Ok("credit"),
        ("customer", "out") | ("supplier", "out") => Ok("debit"),
        _ => Err(Error::invalid("INVALID_BOOK_OR_DIRECTION")),
    }
}

#[derive(Deserialize)]
struct Register {
    source: String,
    bank_account_id: Uuid,
    bank_reference: String,
    bank_business_date: Option<NaiveDate>,
    partner_id: Uuid,
    book: String,
    direction: String,
    currency: String,
    amount_minor: String,
    #[serde(alias = "payer_name")]
    counterparty_name: String,
    #[serde(alias = "payer_account_last_four")]
    counterparty_last_four: Option<String>,
    #[serde(alias = "attachment_ref")]
    evidence_ref: String,
    #[serde(default)]
    partner_ids: Vec<Uuid>,
}

pub async fn register(conn: &mut PgConnection, actor: &Actor, body: Value) -> Result<Value> {
    let hash = digest(&serde_json::to_vec(&body).expect("JSON value"));
    let req: Register = parse(body)?;
    if !matches!(req.source.as_str(), "bank" | "cash") || req.currency != "CNY" {
        return Err(Error::invalid("INVALID_SETTLEMENT_SOURCE"));
    }
    if req
        .partner_ids
        .iter()
        .any(|partner| *partner != req.partner_id)
    {
        return Err(Error::conflict("BANK_FLOW_MULTI_PARTNER_UNSUPPORTED"));
    }
    let side = fund_side(&req.book, &req.direction)?;
    let date = req
        .bank_business_date
        .ok_or_else(|| Error::invalid("BANK_BUSINESS_DATE_REQUIRED"))?;
    let bank_ref = nonempty(&req.bank_reference, 128)?;
    let payer = nonempty(&req.counterparty_name, 200)?;
    let evidence = nonempty(&req.evidence_ref, 500)?;
    if req.source == "bank"
        && !req
            .counterparty_last_four
            .as_ref()
            .is_some_and(|v| v.len() == 4 && v.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(Error::invalid("BANK_ACCOUNT_SUFFIX_REQUIRED"));
    }
    let amount = minor(&req.amount_minor, 1)?;
    let (kind, opened, closed): (String, NaiveDate, Option<NaiveDate>) = missing(
        sqlx::query_as(
            "SELECT kind,opened_on,closed_on FROM bank_account WHERE org_id=$1 AND id=$2 FOR SHARE",
        )
        .bind(actor.org)
        .bind(req.bank_account_id)
        .fetch_optional(&mut *conn)
        .await?,
    )?;
    if kind != req.source {
        return Err(Error::invalid("ACCOUNT_KIND_MISMATCH"));
    }
    crate::auth::advisory(
        conn,
        &format!(
            "bank-flow:{}:{}:{}",
            actor.org, req.bank_account_id, bank_ref
        ),
    )
    .await?;
    let prior: Option<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT id,request_hash FROM settlement WHERE org_id=$1 AND bank_account_id=$2 AND bank_reference=$3",
    ).bind(actor.org).bind(req.bank_account_id).bind(bank_ref).fetch_optional(&mut *conn).await?;
    if let Some((id, original)) = prior {
        if original != hash {
            return Err(Error {
                details: json!({"settlement_id":id}),
                ..Error::conflict("BANK_FLOW_CONFLICT")
            });
        }
        return Ok(json!({"settlement_id":id,"item_id":id,"status":"draft","version":1}));
    }
    if closed.is_some() {
        return Err(Error::conflict("BANK_ACCOUNT_CLOSED"));
    }
    if date < opened
        || date
            > Utc::now()
                .with_timezone(&crate::read::report_offset())
                .date_naive()
    {
        return Err(Error::invalid("INVALID_BANK_BUSINESS_DATE"));
    }
    let flow = if req.source == "bank" {
        let id = Uuid::now_v7();
        let signed = if req.direction == "in" {
            amount
        } else {
            -amount
        };
        let result = sqlx::query("INSERT INTO bank_flow
            (org_id,id,bank_account_id,bank_reference,bank_business_date,currency,signed_minor,evidence_ref,purpose,request_hash)
            VALUES ($1,$2,$3,$4,$5,'CNY',$6,$7,'direct',$8) ON CONFLICT DO NOTHING")
            .bind(actor.org).bind(id).bind(req.bank_account_id).bind(bank_ref).bind(date)
            .bind(signed).bind(evidence).bind(&hash).execute(&mut *conn).await?;
        if result.rows_affected() != 1 {
            return Err(Error::conflict("BANK_FLOW_CONFLICT"));
        }
        Some(id)
    } else {
        None
    };
    let item = clearing::new_item(req.partner_id, "funds", &req.book, side, amount);
    clearing::insert(conn, actor.org, &item).await?;
    sqlx::query("INSERT INTO settlement
        (org_id,id,source,status,direction,bank_account_id,bank_flow_id,bank_reference,bank_business_date,evidence_ref,
         counterparty_name,counterparty_last_four,registered_by,request_hash)
        VALUES ($1,$2,$3,'draft',$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(actor.org).bind(item.id).bind(&req.source).bind(&req.direction).bind(req.bank_account_id)
        .bind(flow).bind(bank_ref).bind(date).bind(evidence).bind(payer).bind(req.counterparty_last_four)
        .bind(actor.id).bind(hash).execute(conn).await?;
    Ok(json!({"settlement_id":item.id,"item_id":item.id,"status":"draft","version":1}))
}

#[derive(sqlx::FromRow)]
struct Settlement {
    status: String,
    direction: String,
    registered_by: Option<Uuid>,
    reversal_of: Option<Uuid>,
    original_version: Option<i64>,
}

async fn get(conn: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Settlement> {
    missing(sqlx::query_as("SELECT status,direction,registered_by,reversal_of,original_version FROM settlement WHERE org_id=$1 AND id=$2")
        .bind(org).bind(id).fetch_optional(conn).await?)
}

#[derive(Deserialize)]
struct Reversal {
    expected_version: i64,
    reason: String,
}

pub async fn request_reversal(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Reversal = parse(body)?;
    let reason = nonempty(&req.reason, 500)?;
    let items = clearing::lock(conn, actor.org, &[id]).await?;
    let original = &items[&id];
    clearing::eligible_funds(conn, actor.org, original).await?;
    check_version(original.version, req.expected_version)?;
    if original.applied_minor != 0 || original.held_minor != 0 {
        return Err(Error::conflict("SETTLEMENT_IN_USE"));
    }
    let row = get(conn, actor.org, id).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM settlement
        WHERE org_id=$1 AND reversal_of=$2 AND status IN ('draft','posted'))",
    )
    .bind(actor.org)
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    if exists {
        return Err(Error::conflict("REVERSAL_ALREADY_ACTIVE"));
    }
    let item = clearing::new_item(
        original.partner_id,
        "funds",
        &original.book,
        clearing::opposite(&original.side),
        original.amount_minor,
    );
    clearing::insert(conn, actor.org, &item).await?;
    let direction = if row.direction == "in" { "out" } else { "in" };
    sqlx::query("INSERT INTO settlement (org_id,id,source,status,direction,registered_by,reversal_of,original_version,reversal_reason)
        VALUES ($1,$2,'reversal','draft',$3,$4,$5,$6,$7)")
        .bind(actor.org).bind(item.id).bind(direction).bind(actor.id).bind(id).bind(original.version).bind(reason)
        .execute(conn).await?;
    Ok(json!({"settlement_id":item.id,"status":"draft","reversal_of":id,"version":1}))
}

#[derive(Deserialize)]
struct Review {
    expected_version: i64,
    #[serde(alias = "action")]
    decision: String,
    review_note: Option<String>,
}

pub async fn review(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Review = parse(body)?;
    let status = match req.decision.as_str() {
        "approve" => "posted",
        "reject" => "rejected",
        _ => return Err(Error::invalid("INVALID_DECISION")),
    };
    let note = req
        .review_note
        .as_deref()
        .map(|n| nonempty(n, 500))
        .transpose()?;
    if status == "rejected" && note.is_none() {
        return Err(Error::invalid("REVIEW_NOTE_REQUIRED"));
    }
    let row = get(conn, actor.org, id).await?;
    let mut ids = vec![id];
    ids.extend(row.reversal_of);
    let items = clearing::lock(conn, actor.org, &ids).await?;
    let row = get(conn, actor.org, id).await?;
    if row.status != "draft" {
        return Err(Error::conflict("SETTLEMENT_REVIEW_REQUIRED"));
    }
    if row.registered_by == Some(actor.id) {
        return Err(Error::forbidden());
    }
    let item = &items[&id];
    check_version(item.version, req.expected_version)?;
    if status == "posted"
        && let Some(original_id) = row.reversal_of
    {
        let original = &items[&original_id];
        clearing::eligible_funds(conn, actor.org, original).await?;
        check_version(
            original.version,
            row.original_version.expect("reversal original version"),
        )?;
        if original.applied_minor != 0 || original.held_minor != 0 {
            return Err(Error::conflict("SETTLEMENT_IN_USE"));
        }
        sqlx::query(
            "UPDATE settlement SET status='reversed',reversed_by=$3,reversed_at=clock_timestamp()
            WHERE org_id=$1 AND id=$2",
        )
        .bind(actor.org)
        .bind(original_id)
        .bind(actor.id)
        .execute(&mut *conn)
        .await?;
        clearing::delta(conn, actor.org, original, 0, 0).await?;
    }
    sqlx::query("UPDATE settlement SET status=$3,reviewed_by=$4,reviewed_at=clock_timestamp(),review_note=$5 WHERE org_id=$1 AND id=$2")
        .bind(actor.org).bind(id).bind(status).bind(actor.id).bind(note).execute(&mut *conn).await?;
    let item = clearing::delta(conn, actor.org, item, 0, 0).await?;
    Ok(json!({"settlement_id":id,"status":status,"version":item.version}))
}
