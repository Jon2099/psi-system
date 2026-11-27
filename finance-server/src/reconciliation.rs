use crate::{
    auth::{Actor, advisory, digest},
    clearing,
    error::{Error, Result, check_version, minor, nonempty, parse, signed_minor},
    missing,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

#[derive(Deserialize)]
struct Fee {
    settlement_id: Uuid,
    fee_kind: String,
    direction: String,
    amount_minor: String,
    currency: String,
    #[serde(alias = "fee_date")]
    statement_date: NaiveDate,
    evidence_ref: String,
    source_line_key: String,
    original_fee_id: Option<Uuid>,
}

pub async fn fee(conn: &mut PgConnection, actor: &Actor, body: Value) -> Result<Value> {
    let hash = digest(&serde_json::to_vec(&body).expect("JSON value"));
    let req: Fee = parse(body)?;
    if req.currency != "CNY"
        || !matches!(req.direction.as_str(), "charge" | "refund")
        || (req.direction == "refund") != req.original_fee_id.is_some()
    {
        return Err(Error::invalid("INVALID_FEE"));
    }
    let amount = minor(&req.amount_minor, 1)?;
    let source = nonempty(&req.source_line_key, 128)?;
    let evidence = nonempty(&req.evidence_ref, 500)?;
    let kind = nonempty(&req.fee_kind, 64)?;
    let items = clearing::lock(conn, actor.org, &[req.settlement_id]).await?;
    let prior: Option<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT id,request_hash FROM fund_fee
        WHERE org_id=$1 AND settlement_id=$2 AND source_line_key=$3",
    )
    .bind(actor.org)
    .bind(req.settlement_id)
    .bind(source)
    .fetch_optional(&mut *conn)
    .await?;
    let id = if let Some((id, original)) = prior {
        if original != hash {
            return Err(Error::conflict("FEE_SOURCE_CONFLICT"));
        }
        id
    } else {
        clearing::eligible_funds(conn, actor.org, &items[&req.settlement_id]).await?;
        if let Some(original) = req.original_fee_id {
            let (settlement, max, original_kind, original_dir): (Uuid,i64,String,String) = missing(sqlx::query_as(
                "SELECT settlement_id,amount_minor,fee_kind,direction FROM fund_fee WHERE org_id=$1 AND id=$2",
            ).bind(actor.org).bind(original).fetch_optional(&mut *conn).await?)?;
            if settlement != req.settlement_id || original_kind != kind || original_dir != "charge"
            {
                return Err(Error::invalid("FEE_ORIGINAL_MISMATCH"));
            }
            let remaining: i64 = sqlx::query_scalar(
                "SELECT ($3-coalesce(sum(amount_minor),0))::bigint FROM fund_fee WHERE org_id=$1 AND original_fee_id=$2",
            ).bind(actor.org).bind(original).bind(max).fetch_one(&mut *conn).await?;
            if remaining < amount {
                return Err(Error::conflict("FEE_REFUND_EXCEEDS_CHARGE"));
            }
        }
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO fund_fee (org_id,id,settlement_id,fee_kind,direction,amount_minor,currency,
            statement_date,evidence_ref,source_line_key,original_fee_id,request_hash)
            VALUES ($1,$2,$3,$4,$5,$6,'CNY',$7,$8,$9,$10,$11)")
            .bind(actor.org).bind(id).bind(req.settlement_id).bind(kind).bind(&req.direction).bind(amount)
            .bind(req.statement_date).bind(evidence).bind(source).bind(req.original_fee_id).bind(hash)
            .execute(&mut *conn).await?;
        id
    };
    Ok(
        json!({"fee_id":id,"settlement_id":req.settlement_id,"direction":req.direction,
        "original_fee_id":req.original_fee_id,"amount_minor":amount.to_string(),"currency":"CNY"}),
    )
}

#[derive(Deserialize)]
struct Match {
    bank_account_id: Uuid,
    bank_reference: String,
    bank_business_date: NaiveDate,
    currency: String,
    signed_minor: String,
    evidence_ref: String,
    lines: Vec<MatchLine>,
}
#[derive(Deserialize, Serialize)]
struct MatchLine {
    merchant_ref: Uuid,
    batch_ref: String,
    source_line_key: String,
    settlement_id: Uuid,
    currency: String,
    signed_minor: String,
    fee_id: Option<Uuid>,
}

async fn bank_difference(
    conn: &mut PgConnection,
    actor: &Actor,
    request: &Match,
    code: &'static str,
    expected: i128,
    actual: i128,
) -> Result<Error> {
    let reference = format!(
        "{}:{}",
        request.bank_account_id,
        request.bank_reference.trim()
    );
    let id = sqlx::query_scalar::<_,Uuid>(
        "INSERT INTO reconciliation_difference
         (org_id,id,statement_date,source,reference,currency,reason_code,reason,expected_minor,actual_minor,evidence_ref)
         VALUES ($1,$2,$3,'bank_match',$4,'CNY',$5,$6,$7,$8,$9) ON CONFLICT DO NOTHING RETURNING id",
    ).bind(actor.org).bind(Uuid::now_v7()).bind(request.bank_business_date).bind(&reference)
     .bind(code).bind(format!("expected {expected}; submitted {actual} minor units"))
     .bind(i64::try_from(expected).ok()).bind(i64::try_from(actual).ok()).bind(request.evidence_ref.trim())
     .fetch_optional(&mut *conn).await?;
    let id = match id {
        Some(id)=>id,
        None=>sqlx::query_scalar("SELECT id FROM reconciliation_difference WHERE org_id=$1
               AND source='bank_match' AND statement_date=$2 AND reference=$3 AND reason_code=$4 AND channel_ref IS NULL")
            .bind(actor.org).bind(request.bank_business_date).bind(reference).bind(code)
            .fetch_one(conn).await?,
    };
    let mut error = Error::conflict(code);
    error.details = json!({"difference_id":id,"expected_minor":expected.to_string(),"actual_minor":actual.to_string()});
    Ok(error)
}

pub async fn match_bank(conn: &mut PgConnection, actor: &Actor, body: Value) -> Result<Value> {
    let mut req: Match = parse(body)?;
    let reference = nonempty(&req.bank_reference, 128)?;
    let evidence = nonempty(&req.evidence_ref, 500)?;
    let amount = signed_minor(&req.signed_minor)?;
    if req.currency != "CNY" || amount == 0 || !(1..=1000).contains(&req.lines.len()) {
        return Err(Error::invalid("INVALID_BANK_MATCH"));
    }
    req.lines.sort_by(|a, b| {
        (&a.merchant_ref, &a.batch_ref, &a.source_line_key).cmp(&(
            &b.merchant_ref,
            &b.batch_ref,
            &b.source_line_key,
        ))
    });
    let hash = digest(&serde_json::to_vec(&json!({
        "bank_account_id":req.bank_account_id,"bank_reference":reference,"bank_business_date":req.bank_business_date,
        "currency":req.currency,"signed_minor":amount.to_string(),"evidence_ref":evidence,"lines":req.lines
    })).expect("JSON value"));
    let (kind, opened, closed): (String, NaiveDate, Option<NaiveDate>) = missing(
        sqlx::query_as(
            "SELECT kind,opened_on,closed_on FROM bank_account WHERE org_id=$1 AND id=$2 FOR SHARE",
        )
        .bind(actor.org)
        .bind(req.bank_account_id)
        .fetch_optional(&mut *conn)
        .await?,
    )?;
    if kind != "bank" || req.bank_business_date < opened {
        return Err(Error::invalid("INVALID_BANK_ACCOUNT_OR_DATE"));
    }
    advisory(
        conn,
        &format!(
            "bank-flow:{}:{}:{}",
            actor.org, req.bank_account_id, reference
        ),
    )
    .await?;
    let prior: Option<(Uuid, String, Vec<u8>)> = sqlx::query_as(
        "SELECT id,purpose,request_hash FROM bank_flow
        WHERE org_id=$1 AND bank_account_id=$2 AND bank_reference=$3",
    )
    .bind(actor.org)
    .bind(req.bank_account_id)
    .bind(reference)
    .fetch_optional(&mut *conn)
    .await?;
    let response = |id| json!({"bank_flow_id":id,"actual_minor":amount.to_string(),"matched_minor":amount.to_string(),"currency":"CNY"});
    if let Some((id, purpose, old_hash)) = prior {
        if purpose == "channel_batch" && old_hash == hash {
            return Ok(response(id));
        }
        return Err(Error::conflict("BANK_FLOW_CONFLICT"));
    }
    if closed.is_some() {
        return Err(Error::conflict("BANK_ACCOUNT_CLOSED"));
    }
    let ids = req
        .lines
        .iter()
        .map(|line| line.settlement_id)
        .collect::<Vec<_>>();
    let items = clearing::lock(conn, actor.org, &ids).await?;
    let mut combined = BTreeMap::<(Uuid, Option<Uuid>), (i128, i64)>::new();
    let mut unique = HashSet::new();
    let mut total = 0i128;
    for line in &req.lines {
        let batch = nonempty(&line.batch_ref, 128)?;
        let source = nonempty(&line.source_line_key, 128)?;
        let signed = signed_minor(&line.signed_minor)?;
        if !unique.insert((line.merchant_ref, batch, source))
            || signed == 0
            || line.currency != req.currency
        {
            return Err(Error::invalid("INVALID_BANK_MATCH_LINE"));
        }
        let settlement = &items[&line.settlement_id];
        clearing::eligible_funds(conn, actor.org, settlement).await?;
        let merchant: Option<Uuid> =
            sqlx::query_scalar("SELECT merchant_id FROM settlement WHERE org_id=$1 AND id=$2")
                .bind(actor.org)
                .bind(settlement.id)
                .fetch_one(&mut *conn)
                .await?;
        if merchant != Some(line.merchant_ref) {
            return Err(Error::invalid("SETTLEMENT_MERCHANT_MISMATCH"));
        }
        let max_signed = if let Some(fee_id) = line.fee_id {
            let (owner,dir,max): (Uuid,String,i64) = missing(sqlx::query_as(
                "SELECT settlement_id,direction,amount_minor FROM fund_fee WHERE org_id=$1 AND id=$2",
            ).bind(actor.org).bind(fee_id).fetch_optional(&mut *conn).await?)?;
            if owner != settlement.id {
                return Err(Error::invalid("MATCH_FEE_MISMATCH"));
            }
            if dir == "charge" { -max } else { max }
        } else if settlement.side == "credit" {
            settlement.amount_minor
        } else {
            -settlement.amount_minor
        };
        if signed.signum() != max_signed.signum() {
            return Err(Error::invalid("MATCH_DIRECTION_MISMATCH"));
        }
        let sum = combined
            .entry((settlement.id, line.fee_id))
            .or_insert((0, max_signed));
        sum.0 += i128::from(signed).abs();
        total += i128::from(signed);
    }
    if total != i128::from(amount) {
        return Err(bank_difference(
            conn,
            actor,
            &req,
            "BANK_MATCH_NOT_BALANCED",
            i128::from(amount),
            total,
        )
        .await?);
    }
    for ((settlement, fee), (requested, max)) in combined {
        let previous: String = sqlx::query_scalar(
            "SELECT coalesce(sum(abs(signed_minor::numeric)),0)::text FROM bank_match_line
            WHERE org_id=$1 AND settlement_id=$2 AND fee_id IS NOT DISTINCT FROM $3",
        )
        .bind(actor.org)
        .bind(settlement)
        .bind(fee)
        .fetch_one(&mut *conn)
        .await?;
        let matched = previous
            .parse::<i128>()
            .map_err(|_| Error::unavailable("BANK_MATCH_TOTAL_INVALID"))?;
        let available = i128::from(max.abs()) - matched;
        if requested > available {
            return Err(bank_difference(
                conn,
                actor,
                &req,
                "BANK_MATCH_CAPACITY",
                available,
                requested,
            )
            .await?);
        }
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO bank_flow
        (org_id,id,bank_account_id,bank_reference,bank_business_date,currency,signed_minor,evidence_ref,purpose,request_hash)
        VALUES ($1,$2,$3,$4,$5,'CNY',$6,$7,'channel_batch',$8)")
        .bind(actor.org).bind(id).bind(req.bank_account_id).bind(reference).bind(req.bank_business_date)
        .bind(amount).bind(evidence).bind(hash).execute(&mut *conn).await?;
    for line in req.lines {
        let result = sqlx::query("INSERT INTO bank_match_line (org_id,id,bank_flow_id,merchant_ref,batch_ref,
            source_line_key,settlement_id,currency,signed_minor,fee_id) VALUES ($1,$2,$3,$4,$5,$6,$7,'CNY',$8,$9)
            ON CONFLICT DO NOTHING")
            .bind(actor.org).bind(Uuid::now_v7()).bind(id).bind(line.merchant_ref).bind(line.batch_ref.trim())
            .bind(line.source_line_key.trim()).bind(line.settlement_id).bind(signed_minor(&line.signed_minor)?)
            .bind(line.fee_id).execute(&mut *conn).await?;
        if result.rows_affected() != 1 {
            return Err(Error::conflict("BANK_MATCH_SOURCE_CONFLICT"));
        }
    }
    Ok(response(id))
}

#[derive(Deserialize)]
struct Resolution {
    resolution: String,
    evidence_ref: String,
}
pub async fn resolve(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Resolution = parse(body)?;
    let resolution = nonempty(&req.resolution, 500)?;
    let evidence = nonempty(&req.evidence_ref, 500)?;
    let status: String = missing(
        sqlx::query_scalar(
            "SELECT status FROM reconciliation_difference WHERE org_id=$1 AND id=$2 FOR UPDATE",
        )
        .bind(actor.org)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?,
    )?;
    if status == "resolved" {
        return Err(Error::conflict("DIFFERENCE_ALREADY_RESOLVED"));
    }
    sqlx::query("UPDATE reconciliation_difference SET status='resolved',resolution=$3,resolution_evidence_ref=$4,
        resolved_by=$5,resolved_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
        .bind(actor.org).bind(id).bind(resolution).bind(evidence).bind(actor.id).execute(conn).await?;
    Ok(
        json!({"difference_id":id,"status":"resolved","resolution":resolution,"resolved_by":actor.id}),
    )
}

#[derive(Deserialize)]
struct Difference {
    statement_date: NaiveDate,
    source: String,
    channel_ref: Option<String>,
    reference: String,
    currency: String,
    reason_code: String,
    reason: String,
    expected_minor: Option<String>,
    actual_minor: Option<String>,
    evidence_ref: Option<String>,
    settlement_id: Option<Uuid>,
    instruction_id: Option<Uuid>,
    bank_flow_id: Option<Uuid>,
    allocation_id: Option<Uuid>,
}
pub async fn record(conn: &mut PgConnection, actor: &Actor, body: Value) -> Result<Value> {
    let req: Difference = parse(body)?;
    if req.currency != "CNY" {
        return Err(Error::invalid("INVALID_CURRENCY"));
    }
    let source = nonempty(&req.source, 64)?;
    if source == "psi_trade_scan" {
        return Err(Error::invalid("RESERVED_DIFFERENCE_SOURCE"));
    }
    let reference = nonempty(&req.reference, 128)?;
    let code = nonempty(&req.reason_code, 64)?;
    let reason = nonempty(&req.reason, 500)?;
    if !code
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
    {
        return Err(Error::invalid("INVALID_REASON_CODE"));
    }
    let expected = req
        .expected_minor
        .as_deref()
        .map(signed_minor)
        .transpose()?;
    let actual = req.actual_minor.as_deref().map(signed_minor).transpose()?;
    let refs: bool = sqlx::query_scalar(
        "SELECT
        ($2::uuid IS NULL OR EXISTS (SELECT 1 FROM settlement WHERE org_id=$1 AND id=$2))
        AND ($3::uuid IS NULL OR EXISTS (SELECT 1 FROM fund_instruction WHERE org_id=$1 AND id=$3))
        AND ($4::uuid IS NULL OR EXISTS (SELECT 1 FROM bank_flow WHERE org_id=$1 AND id=$4))
        AND ($5::uuid IS NULL OR EXISTS (SELECT 1 FROM allocation WHERE org_id=$1 AND id=$5))",
    )
    .bind(actor.org)
    .bind(req.settlement_id)
    .bind(req.instruction_id)
    .bind(req.bank_flow_id)
    .bind(req.allocation_id)
    .fetch_one(&mut *conn)
    .await?;
    if !refs {
        return Err(Error::missing());
    }
    let id = sqlx::query_scalar::<_,Uuid>("INSERT INTO reconciliation_difference (org_id,id,statement_date,source,channel_ref,reference,
        currency,reason_code,reason,expected_minor,actual_minor,evidence_ref,settlement_id,instruction_id,bank_flow_id,allocation_id)
        VALUES ($1,$2,$3,$4,$5,$6,'CNY',$7,$8,$9,$10,$11,$12,$13,$14,$15) ON CONFLICT DO NOTHING RETURNING id")
        .bind(actor.org).bind(Uuid::now_v7()).bind(req.statement_date).bind(source).bind(&req.channel_ref)
        .bind(reference).bind(code).bind(reason).bind(expected).bind(actual).bind(req.evidence_ref)
        .bind(req.settlement_id).bind(req.instruction_id).bind(req.bank_flow_id).bind(req.allocation_id)
        .fetch_optional(&mut *conn).await?;
    let (id, status): (Uuid, String) = if let Some(id) = id {
        (id, "open".into())
    } else {
        sqlx::query_as("SELECT id,status FROM reconciliation_difference WHERE org_id=$1 AND statement_date=$2
            AND source=$3 AND channel_ref IS NOT DISTINCT FROM $4 AND reference=$5 AND reason_code=$6")
            .bind(actor.org).bind(req.statement_date).bind(source).bind(req.channel_ref).bind(reference).bind(code)
            .fetch_one(conn).await?
    };
    Ok(json!({"difference_id":id,"status":status}))
}

#[derive(Deserialize, Serialize)]
struct OpeningLine {
    partner_id: Uuid,
    #[serde(alias = "direction")]
    side: String,
    currency: String,
    amount_minor: String,
    due_on: NaiveDate,
    source_line_key: String,
}
#[derive(Deserialize)]
struct Opening {
    book: String,
    cutoff: NaiveDate,
    source_ref: String,
    lines: Vec<OpeningLine>,
}

pub async fn opening_create(conn: &mut PgConnection, actor: &Actor, body: Value) -> Result<Value> {
    let req: Opening = parse(body)?;
    let evidence = nonempty(&req.source_ref, 500)?;
    if !matches!(req.book.as_str(), "customer" | "supplier")
        || !(1..=5000).contains(&req.lines.len())
    {
        return Err(Error::invalid("INVALID_OPENING_IMPORT"));
    }
    let mut unique = HashSet::new();
    let mut lines = Vec::with_capacity(req.lines.len());
    for line in req.lines {
        if line.partner_id.is_nil()
            || line.currency != "CNY"
            || !matches!(line.side.as_str(), "debit" | "credit")
            || !unique.insert(nonempty(&line.source_line_key, 128)?.to_owned())
        {
            return Err(Error::invalid("INVALID_OPENING_LINE"));
        }
        minor(&line.amount_minor, 1)?;
        lines.push(json!({"id":Uuid::now_v7(),"data":line}));
    }
    let id = Uuid::now_v7();
    let source_hash = digest(
        &serde_json::to_vec(&json!([
            req.book,
            req.cutoff,
            lines.iter().map(|line| &line["data"]).collect::<Vec<_>>()
        ]))
        .expect("JSON value"),
    );
    let inserted = sqlx::query(
        "INSERT INTO opening_import (org_id,id,book,cutoff,source_ref,lines,requested_by,source_hash)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT DO NOTHING",
    )
    .bind(actor.org)
    .bind(id)
    .bind(req.book)
    .bind(req.cutoff)
    .bind(evidence)
    .bind(json!(lines))
    .bind(actor.id)
    .bind(source_hash)
    .execute(conn)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::conflict("OPENING_IMPORT_ALREADY_EXISTS"));
    }
    Ok(json!({"import_id":id,"status":"draft","version":1}))
}

#[derive(Deserialize)]
struct OpeningAction {
    expected_version: i64,
    reason: Option<String>,
}

pub async fn opening_transition(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
    verb: &str,
) -> Result<Value> {
    let req: OpeningAction = parse(body)?;
    let (book,status,version,operator,lines): (String,String,i64,Uuid,Value) = missing(sqlx::query_as(
        "SELECT book,status,version,requested_by,lines FROM opening_import WHERE org_id=$1 AND id=$2 FOR UPDATE",
    ).bind(actor.org).bind(id).fetch_optional(&mut *conn).await?)?;
    check_version(version, req.expected_version)?;
    let mut reversal_ref = None;
    let mut reversal_reason = None;
    let into = match (verb, status.as_str()) {
        ("validate", "draft") => "validated",
        ("approve", "validated") => {
            if operator == actor.id {
                return Err(Error::forbidden());
            }
            sqlx::query("UPDATE opening_import SET status='approved',approved_by=$3,version=version+1 WHERE org_id=$1 AND id=$2")
                .bind(actor.org).bind(id).bind(actor.id).execute(conn).await?;
            return Ok(json!({"import_id":id,"status":"approved","version":version+1}));
        }
        ("post", "approved") => {
            advisory(conn, &format!("opening:{}:{book}", actor.org)).await?;
            let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM opening_import WHERE org_id=$1 AND book=$2 AND status='posted')")
                .bind(actor.org).bind(&book).fetch_one(&mut *conn).await?;
            if exists {
                return Err(Error::conflict("OPENING_IMPORT_ALREADY_POSTED"));
            }
            let rows: Vec<Value> = parse(lines)?;
            for row in rows {
                let line_id: Uuid = parse(row["id"].clone())?;
                let line: OpeningLine = parse(row["data"].clone())?;
                let item = clearing::new_item(
                    line.partner_id,
                    "trade",
                    &book,
                    &line.side,
                    minor(&line.amount_minor, 1)?,
                );
                clearing::insert(conn, actor.org, &item).await?;
                sqlx::query("INSERT INTO open_item (org_id,id,source_system,posting_id,doc_id,line_id,entry_type,due_on)
                    VALUES ($1,$2,'opening',$3,$3,$4,'opening',$5)")
                    .bind(actor.org).bind(item.id).bind(id).bind(line_id).bind(line.due_on).execute(&mut *conn).await?;
            }
            "posted"
        }
        ("reverse", "posted") => {
            if operator == actor.id {
                return Err(Error::forbidden());
            }
            let reason = nonempty(req.reason.as_deref().unwrap_or_default(), 500)?;
            advisory(conn, &format!("opening:{}:{book}", actor.org)).await?;
            let original_ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM open_item WHERE org_id=$1 AND source_system='opening' AND posting_id=$2 ORDER BY id",
            ).bind(actor.org).bind(id).fetch_all(&mut *conn).await?;
            let originals = clearing::lock(conn, actor.org, &original_ids).await?;
            let correction = Uuid::now_v7();
            for prior in originals.values() {
                if prior.applied_minor != 0 || prior.held_minor != 0 {
                    return Err(Error::conflict("OPENING_IMPORT_IN_USE"));
                }
                let item = clearing::new_item(
                    prior.partner_id,
                    "trade",
                    &prior.book,
                    clearing::opposite(&prior.side),
                    prior.amount_minor,
                );
                clearing::insert(conn, actor.org, &item).await?;
                sqlx::query("INSERT INTO open_item (org_id,id,source_system,posting_id,doc_id,line_id,entry_type,original_item_id,due_on)
                    SELECT $1,$2,'opening',$3,$4,$5,'reversal',id,due_on FROM open_item WHERE org_id=$1 AND id=$6")
                    .bind(actor.org).bind(item.id).bind(correction).bind(id).bind(Uuid::now_v7()).bind(prior.id)
                    .execute(&mut *conn).await?;
                let (debit, credit) = clearing::ordered(&item, prior);
                clearing::apply(
                    conn,
                    actor.org,
                    Some(actor.id),
                    clearing::Pair {
                        debit,
                        credit,
                        amount: prior.amount_minor,
                        reason: Some(reason),
                        reverses: None,
                    },
                )
                .await?;
            }
            reversal_reason = Some(reason.to_owned());
            reversal_ref = Some(correction);
            "reversed"
        }

        _ => return Err(Error::conflict("STATE_CONFLICT")),
    };
    sqlx::query(
        "UPDATE opening_import SET status=$3,version=version+1,reversal_ref=$4,reversal_reason=$5,
        reversed_at=CASE WHEN $3='reversed' THEN clock_timestamp() END WHERE org_id=$1 AND id=$2",
    )
    .bind(actor.org)
    .bind(id)
    .bind(into)
    .bind(reversal_ref)
    .bind(reversal_reason)
    .execute(conn)
    .await?;
    Ok(json!({"import_id":id,"status":into,"version":version+1,"reversal_ref":reversal_ref}))
}
