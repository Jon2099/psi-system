use crate::{
    App, accounts, audit,
    auth::Actor,
    clearing,
    error::{Error, Result, check_version, minor, nonempty, parse},
    missing,
};
use axum::http::StatusCode;
use chrono::Utc;
use payment_simulator::{Command, Kind};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, sqlx::FromRow)]
struct Instruction {
    id: Uuid,
    partner_id: Uuid,
    kind: String,
    currency: String,
    amount_minor: i64,
    merchant_id: Uuid,
    counterparty_ref: String,
    original_payment_id: Option<Uuid>,
    refund_reason: Option<String>,
    payee_account_id: Option<Uuid>,
    payee_version: Option<i64>,
    retry_root_id: Uuid,
    status: String,
    requested_by: Uuid,
    approved_by: Option<Uuid>,
    operation_id: Option<Uuid>,
    version: i64,
}

impl Instruction {
    fn kind(&self) -> Kind {
        match self.kind.as_str() {
            "collection" => Kind::Collection,
            "payout" => Kind::Payout,
            "refund" => Kind::Refund,
            _ => unreachable!("invalid persisted instruction kind"),
        }
    }

    fn book_side(&self) -> (&'static str, &'static str) {
        match self.kind() {
            Kind::Collection => ("customer", "credit"),
            Kind::Payout => ("supplier", "debit"),
            Kind::Refund => ("customer", "debit"),
        }
    }

    fn command(&self, org_id: Uuid, snapshot: Option<Value>) -> Command {
        Command {
            org_id,
            instruction_id: self.id,
            merchant_id: self.merchant_id,
            partner_id: self.partner_id,
            kind: self.kind(),
            currency: self.currency.clone(),
            amount_minor: self.amount_minor,
            counterparty_ref: self.counterparty_ref.clone(),
            payee_snapshot: snapshot,
            original_payment_id: self.original_payment_id,
            refund_reason: self.refund_reason.clone(),
        }
    }
}

#[derive(Deserialize)]
struct Source {
    item_id: Uuid,
    amount_minor: String,
}

#[derive(Deserialize)]
struct Create {
    partner_id: Uuid,
    kind: Kind,
    currency: String,
    amount_minor: String,
    #[serde(alias = "merchant_ref")]
    merchant_id: Uuid,
    counterparty_ref: String,
    original_payment_id: Option<Uuid>,
    refund_reason: Option<String>,
    payee_account_id: Option<Uuid>,
    #[serde(alias = "payee_account_version")]
    payee_version: Option<i64>,
    #[serde(default)]
    source_items: Vec<Source>,
}

async fn by_id(conn: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Instruction> {
    missing(
        sqlx::query_as("SELECT * FROM fund_instruction WHERE org_id=$1 AND id=$2 FOR UPDATE")
            .bind(org)
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

async fn lock(conn: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Instruction> {
    let root: Uuid = missing(
        sqlx::query_scalar("SELECT retry_root_id FROM fund_instruction WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?,
    )?;
    let root = by_id(conn, org, root).await?;
    if root.id == id {
        Ok(root)
    } else {
        by_id(conn, org, id).await
    }
}

async fn sources(
    conn: &mut PgConnection,
    org: Uuid,
    id: Uuid,
    status: &str,
) -> Result<BTreeMap<Uuid, i64>> {
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT item_id,amount_minor FROM instruction_hold
        WHERE org_id=$1 AND instruction_id=$2 AND status=$3 ORDER BY item_id",
    )
    .bind(org)
    .bind(id)
    .bind(status)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().collect())
}

async fn matching_items(
    conn: &mut PgConnection,
    org: Uuid,
    instruction: &Instruction,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, clearing::Item>> {
    let (book, side) = instruction.book_side();
    let items = clearing::lock(conn, org, ids).await?;
    clearing::unfrozen(conn, org, ids).await?;
    for item in items.values() {
        if item.kind != "trade"
            || item.partner_id != instruction.partner_id
            || item.book != book
            || item.currency != instruction.currency
            || item.side != clearing::opposite(side)
        {
            return Err(Error::invalid("INSTRUCTION_SOURCE_MISMATCH"));
        }
    }
    if instruction.kind() == Kind::Refund {
        let mismatched: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM unnest($2::uuid[]) AS source(id)
              WHERE NOT EXISTS (SELECT 1 FROM open_item r
                  JOIN allocation a ON a.org_id=r.org_id AND a.debit_item_id=r.original_item_id
                  JOIN settlement s ON s.org_id=a.org_id AND s.id=a.credit_item_id
                  WHERE r.org_id=$1 AND r.id=source.id AND r.entry_type='sales_return'
                    AND s.operation_id=$3 AND s.status='posted' AND a.reverses_allocation_id IS NULL
                    AND NOT EXISTS (SELECT 1 FROM allocation rev WHERE rev.org_id=a.org_id AND rev.reverses_allocation_id=a.id)))",
        ).bind(org).bind(ids).bind(instruction.original_payment_id).fetch_one(conn).await?;
        if mismatched {
            return Err(Error::invalid("REFUND_SOURCE_MISMATCH"));
        }
    }
    Ok(items)
}

async fn insert(
    conn: &mut PgConnection,
    org: Uuid,
    data: &Instruction,
    retry_of: Option<Uuid>,
    items: BTreeMap<Uuid, i64>,
) -> Result<Value> {
    sqlx::query("INSERT INTO fund_instruction
        (org_id,id,partner_id,kind,currency,amount_minor,merchant_id,counterparty_ref,original_payment_id,refund_reason,
         payee_account_id,payee_version,retry_root_id,retry_of,requested_by)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)")
        .bind(org).bind(data.id).bind(data.partner_id).bind(&data.kind).bind(&data.currency).bind(data.amount_minor)
        .bind(data.merchant_id).bind(&data.counterparty_ref).bind(data.original_payment_id).bind(&data.refund_reason)
        .bind(data.payee_account_id).bind(data.payee_version).bind(data.retry_root_id).bind(retry_of).bind(data.requested_by)
        .execute(&mut *conn).await?;
    for (item, amount) in items {
        sqlx::query("INSERT INTO instruction_hold (org_id,instruction_id,item_id,amount_minor) VALUES ($1,$2,$3,$4)")
            .bind(org).bind(data.id).bind(item).bind(amount).execute(&mut *conn).await?;
    }
    Ok(
        json!({"instruction_id":data.id,"status":"draft","version":1,"retry_of":retry_of,"retry_root_id":data.retry_root_id}),
    )
}

pub async fn create(
    app: &App,
    conn: &mut PgConnection,
    actor: &Actor,
    body: Value,
) -> Result<Value> {
    if !app.simulation {
        return Err(Error::new(StatusCode::FORBIDDEN, "ONLINE_PAYMENT_DISABLED"));
    }
    let req: Create = parse(body)?;
    if req.currency != "CNY" || req.merchant_id.is_nil() || req.partner_id.is_nil() {
        return Err(Error::invalid("INVALID_INSTRUCTION"));
    }
    if (req.kind == Kind::Refund) != req.original_payment_id.is_some()
        || (req.kind == Kind::Refund) != req.refund_reason.is_some()
        || (req.kind == Kind::Payout) != req.payee_account_id.is_some()
        || (req.kind == Kind::Payout) != req.payee_version.is_some()
    {
        return Err(Error::invalid("INVALID_INSTRUCTION"));
    }
    let mut items = BTreeMap::new();
    let mut total = 0i64;
    let amount = minor(&req.amount_minor, 1)?;
    if req.source_items.len() > 200 {
        return Err(Error::invalid("INVALID_ITEMS"));
    }
    for item in req.source_items {
        let amount = minor(&item.amount_minor, 1)?;
        total = total
            .checked_add(amount)
            .ok_or_else(|| Error::invalid("INVALID_AMOUNT"))?;
        if items.insert(item.item_id, amount).is_some() {
            return Err(Error::invalid("DUPLICATE_ITEM"));
        }
    }
    if total > amount || (req.kind != Kind::Collection && total != amount) {
        return Err(Error::invalid("SOURCE_AMOUNT_MISMATCH"));
    }
    let id = Uuid::now_v7();
    let data = Instruction {
        id,
        partner_id: req.partner_id,
        kind: req.kind.as_str().into(),
        currency: req.currency,
        amount_minor: amount,
        merchant_id: req.merchant_id,
        counterparty_ref: nonempty(&req.counterparty_ref, 128)?.into(),
        original_payment_id: req.original_payment_id,
        refund_reason: req
            .refund_reason
            .as_deref()
            .map(|s| nonempty(s, 500))
            .transpose()?
            .map(str::to_owned),
        payee_account_id: req.payee_account_id,
        payee_version: req.payee_version,
        retry_root_id: id,
        status: "draft".into(),
        requested_by: actor.id,
        approved_by: None,
        operation_id: None,
        version: 1,
    };
    matching_items(
        conn,
        actor.org,
        &data,
        &items.keys().copied().collect::<Vec<_>>(),
    )
    .await?;
    if let (Some(payee), Some(version)) = (data.payee_account_id, data.payee_version) {
        accounts::ready_payee(conn, actor.org, payee, data.partner_id, version).await?;
    }
    insert(conn, actor.org, &data, None, items).await
}

pub async fn retry(app: &App, conn: &mut PgConnection, actor: &Actor, id: Uuid) -> Result<Value> {
    if !app.simulation {
        return Err(Error::forbidden());
    }
    let mut row = lock(conn, actor.org, id).await?;
    if row.status != "failed" {
        return Err(Error::conflict("STATE_CONFLICT"));
    }
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fund_instruction
        WHERE org_id=$1 AND retry_root_id=$2 AND status NOT IN ('failed','rejected'))",
    )
    .bind(actor.org)
    .bind(row.retry_root_id)
    .fetch_one(&mut *conn)
    .await?;
    if active {
        return Err(Error::conflict("RETRY_ALREADY_ACTIVE"));
    }
    let items = sources(conn, actor.org, id, "released").await?;
    row.id = Uuid::now_v7();
    row.requested_by = actor.id;
    insert(conn, actor.org, &row, Some(id), items).await
}

pub async fn approve(
    app: &App,
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    if !app.simulation {
        return Err(Error::forbidden());
    }
    let req: accounts::Version = parse(body)?;
    let row = lock(conn, actor.org, id).await?;
    if row.requested_by == actor.id {
        return Err(Error::forbidden());
    }
    check_version(row.version, req.expected_version)?;
    if row.status != "draft" {
        return Err(Error::conflict("STATE_CONFLICT"));
    }
    let succeeded: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fund_instruction
        WHERE org_id=$1 AND retry_root_id=$2 AND status='succeeded')",
    )
    .bind(actor.org)
    .bind(row.retry_root_id)
    .fetch_one(&mut *conn)
    .await?;
    if succeeded {
        return Err(Error::conflict("RETRY_ALREADY_ACTIVE"));
    }
    let holds = sources(conn, actor.org, id, "requested").await?;
    let items = matching_items(
        conn,
        actor.org,
        &row,
        &holds.keys().copied().collect::<Vec<_>>(),
    )
    .await?;
    let snapshot = match (row.payee_account_id, row.payee_version) {
        (Some(payee), Some(version)) => {
            Some(accounts::ready_payee(conn, actor.org, payee, row.partner_id, version).await?)
        }
        _ => None,
    };
    for (item_id, amount) in holds {
        let item = &items[&item_id];
        if amount > item.available() {
            return Err(Error::conflict("INSUFFICIENT_BALANCE"));
        }
        clearing::delta(conn, actor.org, item, 0, amount).await?;
    }
    sqlx::query("UPDATE instruction_hold SET status='held' WHERE org_id=$1 AND instruction_id=$2 AND status='requested'")
        .bind(actor.org).bind(id).execute(&mut *conn).await?;
    sqlx::query("UPDATE fund_instruction SET status='approved',approved_by=$3,approved_at=clock_timestamp(),
        payee_snapshot=$4,version=version+1,updated_at=clock_timestamp() WHERE org_id=$1 AND id=$2 AND status='draft' AND version=$5")
        .bind(actor.org).bind(id).bind(actor.id).bind(&snapshot).bind(req.expected_version).execute(&mut *conn).await?;
    let command = row.command(actor.org, snapshot);
    let frozen = json!({"command":command,"request_hash":command.request_hash()});
    crate::events::outbox(
        conn,
        actor.org,
        "payment_simulator",
        id,
        1,
        "SubmitFunds",
        &frozen,
    )
    .await?;
    Ok(json!({"instruction_id":id,"status":"approved","version":row.version+1}))
}

#[derive(Deserialize)]
struct Reject {
    expected_version: i64,
    #[serde(alias = "reject_reason")]
    reason: String,
}

pub async fn reject(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Reject = parse(body)?;
    let row = lock(conn, actor.org, id).await?;
    if row.requested_by == actor.id {
        return Err(Error::forbidden());
    }
    check_version(row.version, req.expected_version)?;
    if row.status != "draft" {
        return Err(Error::conflict("STATE_CONFLICT"));
    }
    sqlx::query("UPDATE fund_instruction SET status='rejected',rejected_by=$3,reject_reason=$4,rejected_at=clock_timestamp(),
        version=version+1,updated_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
        .bind(actor.org).bind(id).bind(actor.id).bind(nonempty(&req.reason,500)?).execute(conn).await?;
    Ok(json!({"instruction_id":id,"status":"rejected","version":row.version+1}))
}

async fn fail(conn: &mut PgConnection, org: Uuid, row: &Instruction, code: &str) -> Result<()> {
    let held = sources(conn, org, row.id, "held").await?;
    let items = clearing::lock(conn, org, &held.keys().copied().collect::<Vec<_>>()).await?;
    for (id, amount) in held {
        clearing::delta(conn, org, &items[&id], 0, -amount).await?;
    }
    sqlx::query(
        "UPDATE instruction_hold SET status='released',released_minor=amount_minor
        WHERE org_id=$1 AND instruction_id=$2 AND status='held'",
    )
    .bind(org)
    .bind(row.id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE fund_instruction SET status='failed',failure_code=$3,failed_at=clock_timestamp(),
        version=version+1,updated_at=clock_timestamp() WHERE org_id=$1 AND id=$2",
    )
    .bind(org)
    .bind(row.id)
    .bind(code)
    .execute(&mut *conn)
    .await?;
    audit(
        conn,
        org,
        None,
        "instruction.failed",
        Some(row.id),
        json!({"failure_code":code}),
    )
    .await
}

struct Confirmed<'a> {
    operation: Uuid,
    amount: i64,
    simulated: bool,
    operator: Option<Uuid>,
    evidence: Option<&'a str>,
}

async fn book(
    conn: &mut PgConnection,
    org: Uuid,
    row: &Instruction,
    result: Confirmed<'_>,
) -> Result<Uuid> {
    let Confirmed {
        operation,
        amount,
        simulated,
        operator,
        evidence,
    } = result;
    if row.operation_id.is_some_and(|id| id != operation) {
        return Err(Error::conflict("OPERATION_MISMATCH"));
    }
    let collision: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM fund_instruction WHERE org_id=$1 AND operation_id=$2 AND id<>$3)")
        .bind(org).bind(operation).bind(row.id).fetch_one(&mut *conn).await?;
    if collision {
        return Err(Error::conflict("OPERATION_MISMATCH"));
    }
    let duplicate: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fund_instruction
        WHERE org_id=$1 AND retry_root_id=$2 AND id<>$3 AND status='succeeded')",
    )
    .bind(org)
    .bind(row.retry_root_id)
    .bind(row.id)
    .fetch_one(&mut *conn)
    .await?;
    let held = sources(conn, org, row.id, "held").await?;
    let previously_released = sources(conn, org, row.id, "released").await?;
    let (book, side) = row.book_side();
    let mut item = clearing::new_item(row.partner_id, "funds", book, side, amount);
    let settlement_id = item.id;
    let ids = held
        .keys()
        .chain(previously_released.keys())
        .copied()
        .collect::<Vec<_>>();
    let originals = clearing::lock(conn, org, &ids).await?;
    clearing::insert(conn, org, &item).await?;
    sqlx::query("INSERT INTO settlement (org_id,id,source,status,direction,instruction_id,operation_id,merchant_id,simulated,evidence_ref)
        VALUES ($1,$2,'payment','posted',$3,$4,$5,$6,$7,$8)")
        .bind(org).bind(item.id).bind(if side=="credit" {"in"} else {"out"})
        .bind(row.id).bind(operation).bind(row.merchant_id).bind(simulated).bind(evidence).execute(&mut *conn).await?;
    let mut remaining = amount;
    let mut unmatched_manual = false;
    for (id, requested) in held.iter().chain(previously_released.iter()) {
        let is_held = held.contains_key(id);
        let original = &originals[id];
        let mut consumed = remaining.min(*requested);
        if duplicate
            || (!is_held
                && (clearing::unfrozen(conn, org, &[*id]).await.is_err()
                    || original.available() < consumed))
        {
            unmatched_manual |= consumed > 0;
            consumed = 0;
        }
        let original = if is_held {
            clearing::delta(conn, org, original, 0, -*requested).await?
        } else {
            original.clone()
        };
        if consumed > 0 {
            let (debit, credit) = clearing::ordered(&item, &original);
            let (_, debit, credit) = clearing::apply(
                conn,
                org,
                operator.or(row.approved_by),
                clearing::Pair {
                    debit,
                    credit,
                    amount: consumed,
                    reason: None,
                    reverses: None,
                },
            )
            .await?;
            item = if debit.id == item.id { debit } else { credit };
        }
        remaining -= consumed;
        sqlx::query("UPDATE instruction_hold SET status=$4,consumed_minor=$5,released_minor=$6,consumed_settlement_id=$7
            WHERE org_id=$1 AND instruction_id=$2 AND item_id=$3")
            .bind(org).bind(row.id).bind(id).bind(if consumed>0 {"settled"} else {"released"})
            .bind(consumed).bind(requested-consumed).bind((consumed>0).then_some(item.id)).execute(&mut *conn).await?;
    }
    sqlx::query("UPDATE fund_instruction SET status='succeeded',failure_code=NULL,failed_at=NULL,operation_id=$3,
        version=version+1,updated_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
        .bind(org).bind(row.id).bind(operation).execute(&mut *conn).await?;
    if duplicate || unmatched_manual || amount != row.amount_minor {
        let code = if duplicate {
            "DUPLICATE_PAYMENT"
        } else if unmatched_manual {
            "ALLOCATION_REVIEW_REQUIRED"
        } else {
            "AMOUNT_MISMATCH"
        };
        sqlx::query("INSERT INTO reconciliation_difference
            (org_id,id,statement_date,source,reference,currency,reason_code,expected_minor,actual_minor,settlement_id,instruction_id,evidence_ref)
            VALUES ($1,$2,(clock_timestamp() AT TIME ZONE 'Asia/Shanghai')::date,'instruction',$3,'CNY',$4,$5,$6,$7,$8,$9)")
            .bind(org).bind(Uuid::now_v7()).bind(row.id.to_string()).bind(code).bind(row.amount_minor).bind(amount)
            .bind(settlement_id).bind(row.id).bind(evidence).execute(&mut *conn).await?;
    }
    audit(conn,org,operator,"instruction.succeeded",Some(row.id),json!({"operation_id":operation,
       "settlement_id":settlement_id,"simulated":simulated,"confirmed_amount_minor":amount.to_string(),
       "previous_status":row.status,"evidence_ref":evidence})).await?;
    Ok(settlement_id)
}

#[derive(Deserialize)]
struct Manual {
    expected_version: i64,
    operation_id: Uuid,
    confirmed_amount_minor: String,
    evidence_ref: String,
}

pub async fn confirm(
    app: &App,
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Manual = parse(body)?;
    let evidence = nonempty(&req.evidence_ref, 500)?;
    let amount = minor(&req.confirmed_amount_minor, 1)?;
    let row = lock(conn, actor.org, id).await?;
    if row.requested_by == actor.id {
        return Err(Error::forbidden());
    }
    check_version(row.version, req.expected_version)?;
    if !matches!(row.status.as_str(), "failed" | "review") || amount > row.amount_minor {
        return Err(Error::conflict("INSTRUCTION_REVIEW_REQUIRED"));
    }
    // The local simulator applies the operation and posting in one database transaction.
    // A descendant still marked approved under the same root lock can be stopped safely.
    if app.simulation {
        let descendants: Vec<Instruction> = sqlx::query_as(
            "SELECT * FROM fund_instruction WHERE org_id=$1 AND retry_root_id=$2 AND id<>$3
             AND status='approved' ORDER BY id FOR UPDATE",
        )
        .bind(actor.org)
        .bind(row.retry_root_id)
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        for child in descendants {
            fail(conn, actor.org, &child, "RETRY_STOPPED").await?;
        }
    }
    let settlement_id = book(
        conn,
        actor.org,
        &row,
        Confirmed {
            operation: req.operation_id,
            amount,
            simulated: app.simulation,
            operator: Some(actor.id),
            evidence: Some(evidence),
        },
    )
    .await?;
    Ok(
        json!({"instruction_id":id,"settlement_id":settlement_id,"status":"succeeded","version":row.version+1}),
    )
}

pub async fn work(app: &App) -> Result<bool> {
    if !app.simulation {
        return Ok(false);
    }
    let mut tx = app.db.begin().await?;
    let next:Option<(Uuid,Uuid,Uuid,Value)>=sqlx::query_as(
        "SELECT o.org_id,o.aggregate_id,o.event_id,o.payload
         FROM finance_outbox o
         JOIN fund_instruction f ON f.org_id=o.org_id AND f.id=o.aggregate_id
         JOIN fund_instruction root ON root.org_id=f.org_id AND root.id=f.retry_root_id
         WHERE o.destination='payment_simulator' AND o.delivered_at IS NULL AND o.dead_at IS NULL AND o.next_attempt_at<=now()
         ORDER BY o.next_attempt_at,o.event_id LIMIT 1 FOR UPDATE OF root SKIP LOCKED",
    ).fetch_optional(&mut *tx).await?;
    let Some((org, id, event_id, payload)) = next else {
        return Ok(false);
    };
    let row = by_id(&mut tx, org, id).await?;
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM finance_outbox
        WHERE org_id=$1 AND event_id=$2 AND delivered_at IS NULL AND next_attempt_at<=now())",
    )
    .bind(org)
    .bind(event_id)
    .fetch_one(&mut *tx)
    .await?;
    if !pending {
        return Ok(false);
    }
    sqlx::query("SAVEPOINT payment_posting")
        .execute(&mut *tx)
        .await?;
    let outcome = execute_approved(&mut tx, org, &row, payload).await;
    if let Err(error) = outcome {
        sqlx::query("ROLLBACK TO SAVEPOINT payment_posting")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE finance_outbox SET attempts=attempts+1,
            next_attempt_at=now()+make_interval(secs=>power(2,least(attempts+1,8)))
            WHERE org_id=$1 AND event_id=$2 AND delivered_at IS NULL",
        )
        .bind(org)
        .bind(event_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Err(error);
    }
    sqlx::query(
        "UPDATE finance_outbox SET delivered_at=clock_timestamp(),attempts=attempts+1
        WHERE org_id=$1 AND event_id=$2",
    )
    .bind(org)
    .bind(event_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

async fn execute_approved(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    row: &Instruction,
    payload: Value,
) -> Result<()> {
    let id = row.id;
    if row.status == "approved" {
        let prior: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM fund_instruction
            WHERE org_id=$1 AND retry_root_id=$2 AND id<>$3 AND status='succeeded')",
        )
        .bind(org)
        .bind(row.retry_root_id)
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
        if prior {
            fail(tx, org, row, "RETRY_STOPPED").await?;
        } else {
            let command: Command = parse(payload["command"].clone())?;
            if command.request_hash() != parse::<Vec<u8>>(payload["request_hash"].clone())?
                || command.org_id != org
                || command.instruction_id != id
                || command.merchant_id != row.merchant_id
            {
                return Err(Error::conflict("INVALID_FROZEN_COMMAND"));
            }
            match payment_simulator::submit(tx, &command).await {
                Ok(receipt) => {
                    book(
                        tx,
                        org,
                        row,
                        Confirmed {
                            operation: receipt.operation_id,
                            amount: row.amount_minor,
                            simulated: receipt.simulated,
                            operator: None,
                            evidence: None,
                        },
                    )
                    .await?;
                }
                Err(payment_simulator::Error::RefundUnavailable) => {
                    fail(tx, org, row, "REFUND_UNAVAILABLE").await?
                }
                Err(payment_simulator::Error::InvalidCommand) => {
                    fail(tx, org, row, "INVALID_PAYMENT_COMMAND").await?
                }
                Err(payment_simulator::Error::Database(error)) => return Err(error.into()),
                Err(payment_simulator::Error::IdempotencyConflict) => {
                    sqlx::query("UPDATE fund_instruction SET status='review',review_reason='IDEMPOTENCY_CONFLICT',
                        version=version+1,updated_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
                        .bind(org).bind(id).execute(&mut **tx).await?;
                    sqlx::query("INSERT INTO reconciliation_difference
                        (org_id,id,statement_date,source,channel_ref,reference,currency,reason_code,reason,
                         expected_minor,actual_minor,instruction_id)
                        VALUES ($1,$2,$3,'instruction',$4,$5,$6,'OTHER','IDEMPOTENCY_CONFLICT',$7,$7,$8)
                        ON CONFLICT DO NOTHING")
                        .bind(org)
                        .bind(Uuid::now_v7())
                        .bind(Utc::now().with_timezone(&crate::read::report_offset()).date_naive())
                        .bind(row.merchant_id.to_string())
                        .bind(id.to_string())
                        .bind(&row.currency)
                        .bind(row.amount_minor)
                        .bind(id)
                        .execute(&mut **tx)
                        .await?;
                    audit(
                        tx,
                        org,
                        None,
                        "instruction.review",
                        Some(id),
                        json!({"reason":"IDEMPOTENCY_CONFLICT"}),
                    )
                    .await?;
                }
                Err(payment_simulator::Error::Disabled) => {
                    return Err(Error::unavailable("PAYMENT_SIMULATOR_DISABLED"));
                }
            }
        }
    }
    Ok(())
}
