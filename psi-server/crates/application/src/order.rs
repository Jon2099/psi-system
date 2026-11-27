use crate::{
    command::{Command, Error, Result},
    stock::lock_scope,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Kind {
    Purchase,
    Sales,
}
impl Kind {
    pub fn resource(self) -> &'static str {
        match self {
            Self::Purchase => "purchase_order",
            Self::Sales => "sales_order",
        }
    }
    fn fulfilled(self) -> &'static str {
        match self {
            Self::Purchase => "received",
            Self::Sales => "shipped",
        }
    }
    pub fn roles(self) -> &'static [&'static str] {
        match self {
            Self::Purchase => &["purchaser", "warehouse_operator", "warehouse_supervisor"],
            Self::Sales => &["salesperson", "warehouse_operator", "warehouse_supervisor"],
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Action {
    Cancel,
    CloseRemainder,
    Reopen,
}
impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Cancel => "order.cancel",
            Self::CloseRemainder => "order.close_remainder",
            Self::Reopen => "order.reopen",
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub expected_version: i64,
    pub reason: String,
    pub line_ids: Option<Vec<Uuid>>,
    pub quantity: Option<String>,
}
#[derive(sqlx::FromRow)]
struct Line {
    id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    qty_scale: i16,
    has_fulfillment: bool,
    remaining: bool,
    has_closed: bool,
}
#[derive(sqlx::FromRow)]
struct Hold {
    id: Uuid,
    lot_id: Uuid,
    bucket_id: Uuid,
}
async fn lock_and_release(
    db: &mut PgConnection,
    cmd: &Command<'_>,
    member: Uuid,
    lines: &[Line],
    release: bool,
    reason: &str,
) -> Result<Vec<Uuid>> {
    let org = cmd.org;
    let ids = lines.iter().map(|l| l.id).collect::<Vec<_>>();
    let holds: Vec<Hold> = if release {
        sqlx::query_as("SELECT id,lot_id,bucket_id FROM reservation
            WHERE org_id=$1 AND sales_line_id=ANY($2) AND state IN ('active','pending_realloc') ORDER BY id").bind(org).bind(&ids).fetch_all(&mut *db).await?
    } else {
        vec![]
    };
    let lots = holds.iter().map(|h| h.lot_id).collect::<Vec<_>>();
    sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE")
        .bind(org)
        .bind(lots)
        .fetch_all(&mut *db)
        .await?;
    for (wh, sku) in lines
        .iter()
        .map(|l| (l.warehouse_id, l.sku_id))
        .collect::<BTreeSet<_>>()
    {
        lock_scope(db, org, wh, sku).await?;
    }
    let buckets = holds.iter().map(|h| h.bucket_id).collect::<Vec<_>>();
    sqlx::query(
        "SELECT id FROM stock_balance WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE",
    )
    .bind(org)
    .bind(buckets)
    .fetch_all(&mut *db)
    .await?;
    let mut released = Vec::new();
    for hold in holds {
        let quantity:Option<String>=sqlx::query_scalar("WITH current AS MATERIALIZED (
            SELECT id,(allocated-released-shipped)::qty::text AS qty FROM reservation WHERE org_id=$1 AND id=$2
            AND state IN ('active','pending_realloc') FOR UPDATE)
            UPDATE reservation r SET released=allocated-shipped,state='released',released_at=clock_timestamp(),released_by=$3,
            released_reason=$4,version=version+1 FROM current WHERE r.org_id=$1 AND r.id=current.id RETURNING current.qty")
            .bind(org).bind(hold.id).bind(member).bind(reason).fetch_optional(&mut *db).await?;
        let Some(quantity) = quantity else { continue };
        sqlx::query(include_str!("sales/release_balance.sql"))
            .bind(org)
            .bind(hold.bucket_id)
            .bind(hold.id)
            .bind(quantity)
            .bind(Uuid::now_v7())
            .bind("release")
            .bind(member.to_string())
            .bind(reason)
            .execute(&mut *db)
            .await?;
        released.push(hold.id);
    }
    Ok(released)
}
pub async fn change(
    pool: &PgPool,
    cmd: Command<'_>,
    kind: Kind,
    id: Uuid,
    action: Action,
    input: Change,
) -> Result<Value> {
    let selected = input.line_ids.as_ref();
    if input.expected_version < 1
        || input.reason.trim().is_empty()
        || selected.is_some_and(|ids| {
            ids.is_empty() || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
        })
        || (action == Action::Cancel && selected.is_some())
        || (input.quantity.is_some()
            && (action != Action::Reopen || selected.map(Vec::len) != Some(1)))
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let org = cmd.org;
    let role = if action == Action::Reopen {
        "warehouse_supervisor"
    } else if kind == Kind::Sales {
        "salesperson"
    } else {
        "purchaser"
    };
    let member = cmd.require_role(&mut tx, role).await?;
    // Identifiers are chosen exclusively by the typed route. All request values are bound parameters.
    let table = kind.resource();
    let fulfilled = kind.fulfilled();
    let (status, version): (String, i64) = sqlx::query_as(&format!(
        "SELECT status,version FROM {table} WHERE org_id=$1 AND id=$2 FOR UPDATE"
    ))
    .bind(org)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Hidden)?;
    let mut rows:Vec<Line>=sqlx::query_as(&format!("SELECT l.id,l.sku_id,l.warehouse_id,s.qty_scale,l.{fulfilled}>0 AS has_fulfillment,
        l.ordered>l.{fulfilled}+l.closed AS remaining,l.closed>0 AS has_closed FROM {table}_line l JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
        WHERE l.org_id=$1 AND l.order_id=$2 AND ($3::uuid[] IS NULL OR l.id=ANY($3)) ORDER BY l.id FOR UPDATE OF l FOR SHARE OF s"))
        .bind(org).bind(id).bind(selected).fetch_all(&mut *tx).await?;
    if rows.is_empty() || selected.is_some_and(|ids| ids.len() != rows.len()) {
        return Err(Error::Hidden);
    }
    let mut wh = rows.iter().map(|l| l.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut wh, false)
        .await
        .map_err(Error::hide_denied)?;
    let hash = Sha256::digest(
        serde_json::to_vec(&(kind, id, action, &input)).expect("serializable order change"),
    );
    if let Some(reply) = cmd.claim(&mut tx, member, action.name(), id, &hash).await? {
        tx.commit().await?;
        return Ok(reply);
    }
    if version != input.expected_version {
        return Err(Error::Version);
    }
    let eligible = match action {
        Action::Cancel => {
            matches!(status.as_str(), "draft" | "confirmed")
                && rows.iter().all(|l| !l.has_fulfillment)
        }
        Action::CloseRemainder => status == "confirmed",
        Action::Reopen => matches!(status.as_str(), "confirmed" | "closed"),
    };
    if !eligible {
        return Err(Error::State);
    }
    let eligible_line = |l: &Line| match action {
        Action::Cancel => true,
        Action::CloseRemainder => l.remaining,
        Action::Reopen => l.has_closed,
    };
    if selected.is_some() && rows.iter().any(|l| !eligible_line(l)) {
        return Err(Error::State);
    }
    rows.retain(eligible_line);
    if rows.is_empty() {
        return Err(Error::State);
    }
    if let Some(q) = &input.quantity
        && psi_domain::positive_or_zero(q, rows[0].qty_scale as u32) != Ok(true)
    {
        return Err(Error::Invalid);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut wh, true)
        .await?;
    let released = lock_and_release(
        &mut tx,
        &cmd,
        member,
        &rows,
        kind == Kind::Sales && action != Action::Reopen,
        &input.reason,
    )
    .await?;
    let ids = rows.iter().map(|l| l.id).collect::<Vec<_>>();
    let updates: Vec<(Uuid, String, String)> = if action == Action::Reopen {
        sqlx::query_as(&format!("WITH old AS (SELECT id,closed,coalesce($3::text::qty,closed) AS delta FROM {table}_line WHERE org_id=$1 AND id=ANY($2))
            UPDATE {table}_line l SET closed=l.closed-old.delta FROM old WHERE l.org_id=$1 AND l.id=old.id AND old.delta<=old.closed
            RETURNING l.id,old.delta::qty::text,l.closed::text")).bind(org).bind(&ids).bind(&input.quantity).fetch_all(&mut *tx).await?
    } else {
        sqlx::query_as(&format!("WITH old AS MATERIALIZED (SELECT id,ordered-{fulfilled}-closed AS delta FROM {table}_line WHERE org_id=$1 AND id=ANY($2))
            UPDATE {table}_line l SET closed=l.ordered-l.{fulfilled} FROM old WHERE l.org_id=$1 AND l.id=old.id RETURNING l.id,old.delta::qty::text,l.closed::text"))
            .bind(org).bind(&ids).fetch_all(&mut *tx).await?
    };
    if updates.len() != rows.len() {
        return Err(Error::State);
    }
    let next = match action {
        Action::Cancel => "cancelled",
        Action::Reopen => "confirmed",
        Action::CloseRemainder => {
            let remains:bool=sqlx::query_scalar(&format!("SELECT EXISTS(SELECT FROM {table}_line WHERE org_id=$1 AND order_id=$2 AND ordered>{fulfilled}+closed)"))
                .bind(org).bind(id).fetch_one(&mut *tx).await?;
            if remains { "confirmed" } else { "closed" }
        }
    };
    sqlx::query(&format!(
        "UPDATE {table} SET status=$3,version=version+1 WHERE org_id=$1 AND id=$2"
    ))
    .bind(org)
    .bind(id)
    .bind(next)
    .execute(&mut *tx)
    .await?;
    let mut updates = updates;
    updates.sort_by_key(|row| row.0);
    let lines = updates
        .iter()
        .map(|(id, delta, closed)| json!({"line_id":id,"quantity":delta,"closed":closed}))
        .collect::<Vec<_>>();
    let reply = json!({"kind":table,"id":id,"version":version+1,"status":next,"reason":input.reason,"lines":lines,"released_reservation_ids":released});
    cmd.finish(&mut tx, member, action.name(), id, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
