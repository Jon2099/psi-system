use crate::{
    auth::Actor,
    error::{Error, Result, check_version, minor, nonempty, parse},
    missing,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Item {
    pub id: Uuid,
    pub partner_id: Uuid,
    pub kind: String,
    pub book: String,
    pub side: String,
    pub currency: String,
    pub amount_minor: i64,
    pub applied_minor: i64,
    pub held_minor: i64,
    pub version: i64,
}

impl Item {
    pub fn available(&self) -> i64 {
        self.amount_minor - self.applied_minor - self.held_minor
    }

    pub fn balance(&self) -> Value {
        json!({"item_id":self.id,"version":self.version,
            "unapplied_minor":(self.amount_minor-self.applied_minor).to_string(),
            "available_minor":self.available().to_string()})
    }
}

pub async fn lock(
    conn: &mut PgConnection,
    org: Uuid,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, Item>> {
    let rows: Vec<Item> = sqlx::query_as(
        "SELECT * FROM clearing_item WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE",
    )
    .bind(org)
    .bind(ids)
    .fetch_all(conn)
    .await?;
    if ids.iter().any(|id| !rows.iter().any(|r| r.id == *id)) {
        return Err(Error::missing());
    }
    Ok(rows.into_iter().map(|row| (row.id, row)).collect())
}

pub async fn insert(conn: &mut PgConnection, org: Uuid, item: &Item) -> Result<()> {
    sqlx::query(
        "INSERT INTO clearing_item (org_id,id,partner_id,kind,book,side,currency,amount_minor)
                  VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(org)
    .bind(item.id)
    .bind(item.partner_id)
    .bind(&item.kind)
    .bind(&item.book)
    .bind(&item.side)
    .bind(&item.currency)
    .bind(item.amount_minor)
    .execute(conn)
    .await?;
    Ok(())
}

pub fn new_item(partner_id: Uuid, kind: &str, book: &str, side: &str, amount_minor: i64) -> Item {
    Item {
        id: Uuid::now_v7(),
        partner_id,
        kind: kind.into(),
        book: book.into(),
        side: side.into(),
        currency: "CNY".into(),
        amount_minor,
        applied_minor: 0,
        held_minor: 0,
        version: 1,
    }
}

pub fn opposite(side: &str) -> &'static str {
    if side == "debit" { "credit" } else { "debit" }
}

pub async fn delta(
    conn: &mut PgConnection,
    org: Uuid,
    item: &Item,
    applied: i64,
    held: i64,
) -> Result<Item> {
    let row = sqlx::query_as("SELECT * FROM apply_item_delta($1,$2,$3,$4,$5)")
        .bind(org)
        .bind(item.id)
        .bind(item.version)
        .bind(applied)
        .bind(held)
        .fetch_optional(conn)
        .await?;
    row.ok_or_else(|| Error::conflict("VERSION_CONFLICT"))
}

pub async fn unfrozen(conn: &mut PgConnection, org: Uuid, ids: &[Uuid]) -> Result<()> {
    let frozen: bool = sqlx::query_scalar(
        "SELECT EXISTS
        (SELECT 1 FROM reversal_hold_line WHERE org_id=$1 AND item_id=ANY($2) AND active)",
    )
    .bind(org)
    .bind(ids)
    .fetch_one(conn)
    .await?;
    if frozen {
        return Err(Error::conflict("ITEM_FROZEN"));
    }
    Ok(())
}

pub async fn eligible_funds(conn: &mut PgConnection, org: Uuid, item: &Item) -> Result<()> {
    if item.kind != "funds" {
        return Err(Error::invalid("ALLOCATION_KIND_UNSUPPORTED"));
    }
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM settlement
        WHERE org_id=$1 AND id=$2 AND status='posted' AND reversal_of IS NULL)",
    )
    .bind(org)
    .bind(item.id)
    .fetch_one(conn)
    .await?
    {
        return Err(Error::conflict("SETTLEMENT_NOT_POSTED"));
    }
    Ok(())
}

pub fn pair_matches(debit: &Item, credit: &Item) -> Result<()> {
    if debit.id == credit.id
        || debit.side != "debit"
        || credit.side != "credit"
        || debit.partner_id != credit.partner_id
        || debit.book != credit.book
        || debit.currency != credit.currency
    {
        return Err(Error::invalid("ALLOCATION_ENDPOINT_MISMATCH"));
    }
    Ok(())
}

pub struct Pair<'a> {
    pub debit: &'a Item,
    pub credit: &'a Item,
    pub amount: i64,
    pub reason: Option<&'a str>,
    pub reverses: Option<Uuid>,
}

pub async fn apply(
    conn: &mut PgConnection,
    org: Uuid,
    actor: Option<Uuid>,
    pair: Pair<'_>,
) -> Result<(Uuid, Item, Item)> {
    let Pair {
        debit,
        credit,
        amount,
        reason,
        reverses,
    } = pair;
    pair_matches(debit, credit)?;
    let applied = if reverses.is_some() { -amount } else { amount };
    if (applied > 0 && amount > debit.available().min(credit.available()))
        || (applied < 0 && amount > debit.applied_minor.min(credit.applied_minor))
    {
        return Err(Error::conflict("INSUFFICIENT_BALANCE"));
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO allocation
        (org_id,id,debit_item_id,credit_item_id,debit_kind,credit_kind,partner_id,book,currency,amount_minor,
         reverses_allocation_id,reason,operator_member_id)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(org).bind(id).bind(debit.id).bind(credit.id).bind(&debit.kind).bind(&credit.kind)
        .bind(debit.partner_id).bind(&debit.book).bind(&debit.currency).bind(amount)
        .bind(reverses).bind(reason).bind(actor).execute(&mut *conn).await?;
    let debit = delta(conn, org, debit, applied, 0).await?;
    let credit = delta(conn, org, credit, applied, 0).await?;
    Ok((id, debit, credit))
}

pub fn ordered<'a>(a: &'a Item, b: &'a Item) -> (&'a Item, &'a Item) {
    if a.side == "debit" { (a, b) } else { (b, a) }
}

fn receipt(id: Uuid, debit: &Item, credit: &Item, amount: i64) -> Value {
    json!({"allocation_id":id,"amount_minor":amount.to_string(),"currency":debit.currency,
        "debit":debit.balance(),"credit":credit.balance()})
}

#[derive(Deserialize)]
struct Direct {
    debit_item_id: Uuid,
    credit_item_id: Uuid,
    amount_minor: String,
    expected_debit_version: i64,
    expected_credit_version: i64,
}

pub async fn direct(conn: &mut PgConnection, actor: &Actor, body: Value) -> Result<Value> {
    let req: Direct = parse(body)?;
    let ids = [req.debit_item_id, req.credit_item_id];
    let items = lock(conn, actor.org, &ids).await?;
    let (debit, credit) = (&items[&ids[0]], &items[&ids[1]]);
    if debit.kind != "trade" || credit.kind != "trade" {
        return Err(Error::invalid("ALLOCATION_KIND_UNSUPPORTED"));
    }
    check_version(debit.version, req.expected_debit_version)?;
    check_version(credit.version, req.expected_credit_version)?;
    pair_matches(debit, credit)?;
    unfrozen(conn, actor.org, &ids).await?;
    let amount = minor(&req.amount_minor, 1)?;
    let (id, debit, credit) = apply(
        conn,
        actor.org,
        Some(actor.id),
        Pair {
            debit,
            credit,
            amount,
            reason: None,
            reverses: None,
        },
    )
    .await?;
    Ok(receipt(id, &debit, &credit, amount))
}

#[derive(Deserialize)]
struct Reverse {
    expected_debit_version: i64,
    expected_credit_version: i64,
    reason: String,
}

pub async fn reverse(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Reverse = parse(body)?;
    let reason = nonempty(&req.reason, 500)?;
    let (debit_id, credit_id, amount, reverses): (Uuid, Uuid, i64, Option<Uuid>) = missing(sqlx::query_as(
        "SELECT debit_item_id,credit_item_id,amount_minor,reverses_allocation_id FROM allocation WHERE org_id=$1 AND id=$2",
    ).bind(actor.org).bind(id).fetch_optional(&mut *conn).await?)?;
    if reverses.is_some() {
        return Err(Error::invalid("INVALID_ALLOCATION_REVERSAL"));
    }
    let ids = [debit_id, credit_id];
    let items = lock(conn, actor.org, &ids).await?;
    let has_reverse: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM allocation WHERE org_id=$1 AND reverses_allocation_id=$2)",
    )
    .bind(actor.org)
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    if has_reverse {
        return Err(Error::conflict("ALLOCATION_ALREADY_REVERSED"));
    }
    let (debit, credit) = (&items[&debit_id], &items[&credit_id]);
    for (item, version) in [
        (debit, req.expected_debit_version),
        (credit, req.expected_credit_version),
    ] {
        check_version(item.version, version)?;
        if item.kind == "funds" {
            eligible_funds(conn, actor.org, item).await?;
        }
    }
    unfrozen(conn, actor.org, &ids).await?;
    let (reversal_id, debit, credit) = apply(
        conn,
        actor.org,
        Some(actor.id),
        Pair {
            debit,
            credit,
            amount,
            reason: Some(reason),
            reverses: Some(id),
        },
    )
    .await?;
    let mut response = receipt(reversal_id, &debit, &credit, amount);
    response["reverses_allocation_id"] = json!(id);
    Ok(response)
}

#[derive(Deserialize)]
struct Offset {
    #[serde(alias = "settlement_id")]
    target_settlement_id: Uuid,
    expected_version: i64,
    expected_target_version: i64,
    amount_minor: String,
    reason: String,
}

pub async fn offset(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Offset = parse(body)?;
    let items = lock(conn, actor.org, &[id, req.target_settlement_id]).await?;
    let (left, right) = (&items[&id], &items[&req.target_settlement_id]);
    for (item, version) in [
        (left, req.expected_version),
        (right, req.expected_target_version),
    ] {
        eligible_funds(conn, actor.org, item).await?;
        check_version(item.version, version)?;
    }
    let amount = minor(&req.amount_minor, 1)?;
    let reason = nonempty(&req.reason, 500)?;
    let (debit, credit) = ordered(left, right);
    let (id, debit, credit) = apply(
        conn,
        actor.org,
        Some(actor.id),
        Pair {
            debit,
            credit,
            amount,
            reason: Some(reason),
            reverses: None,
        },
    )
    .await?;
    Ok(receipt(id, &debit, &credit, amount))
}

#[derive(Deserialize)]
struct Target {
    item_id: Uuid,
    amount_minor: String,
    expected_version: i64,
}
#[derive(Deserialize)]
struct Allocate {
    #[serde(alias = "expected_version")]
    expected_settlement_version: i64,
    #[serde(alias = "lines")]
    items: Vec<Target>,
}

pub async fn allocate(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Allocate = parse(body)?;
    if !(1..=200).contains(&req.items.len()) {
        return Err(Error::invalid("INVALID_ITEMS"));
    }
    let mut targets = BTreeMap::<Uuid, (i64, i64)>::new();
    let mut total = 0i64;
    for line in req.items {
        let amount = minor(&line.amount_minor, 1)?;
        total = total
            .checked_add(amount)
            .ok_or_else(|| Error::invalid("INVALID_AMOUNT"))?;
        let entry = targets
            .entry(line.item_id)
            .or_insert((0, line.expected_version));
        if entry.1 != line.expected_version {
            return Err(Error::invalid("INVALID_VERSION"));
        }
        entry.0 += amount;
    }
    let mut ids: Vec<_> = targets.keys().copied().collect();
    ids.push(id);
    let items = lock(conn, actor.org, &ids).await?;
    let mut funds = items[&id].clone();
    eligible_funds(conn, actor.org, &funds).await?;
    check_version(funds.version, req.expected_settlement_version)?;
    unfrozen(conn, actor.org, &ids).await?;
    if total > funds.available() {
        return Err(Error::conflict("INSUFFICIENT_BALANCE"));
    }
    let mut receipts = Vec::with_capacity(targets.len());
    for (item_id, (amount, version)) in targets {
        let item = &items[&item_id];
        if item.kind != "trade" {
            return Err(Error::invalid("ALLOCATION_KIND_UNSUPPORTED"));
        }
        check_version(item.version, version)?;
        let (debit, credit) = ordered(&funds, item);
        let (allocation, debit, credit) = apply(
            conn,
            actor.org,
            Some(actor.id),
            Pair {
                debit,
                credit,
                amount,
                reason: None,
                reverses: None,
            },
        )
        .await?;
        receipts.push(receipt(allocation, &debit, &credit, amount));
        funds = if debit.id == id { debit } else { credit };
    }
    Ok(json!({"allocations":receipts,"settlement":funds.balance()}))
}

#[derive(Deserialize)]
struct Preview {
    item_ids: Vec<Uuid>,
}

pub async fn preview(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Preview = parse(body)?;
    if !(1..=200).contains(&req.item_ids.len()) {
        return Err(Error::invalid("INVALID_ITEMS"));
    }
    let mut ids = req.item_ids.clone();
    ids.push(id);
    let items = lock(conn, actor.org, &ids).await?;
    let funds = &items[&id];
    eligible_funds(conn, actor.org, funds).await?;
    unfrozen(conn, actor.org, &ids).await?;
    let mut available = funds.available();
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::with_capacity(req.item_ids.len());
    for id in req.item_ids {
        if !seen.insert(id) {
            return Err(Error::invalid("DUPLICATE_ITEM"));
        }
        let item = &items[&id];
        if item.kind != "trade" {
            return Err(Error::invalid("ALLOCATION_KIND_UNSUPPORTED"));
        }
        let (debit, credit) = ordered(funds, item);
        pair_matches(debit, credit)?;
        let amount = available.min(item.available());
        available -= amount;
        rows.push(
            json!({"item_id":id,"amount_minor":amount.to_string(),"expected_version":item.version}),
        );
    }
    Ok(
        json!({"items":rows,"expected_settlement_version":funds.version,"remaining_minor":available.to_string()}),
    )
}
