use super::{Source, digest, sources, terms};
use crate::{
    command::{Command, Error, Result},
    stock::lock_scope,
    trade::Trade,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Post {
    pub expected_version: i64,
    pub lines: Vec<Actual>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Actual {
    pub reservation_id: Uuid,
    pub line_id: Option<Uuid>,
    pub actual_qty: String,
    pub unit_qty: Option<String>,
    pub lot_id: Option<Uuid>,
    pub serial_no: Option<String>,
}
#[derive(sqlx::FromRow)]
struct Draft {
    id: Uuid,
    reservation_id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    unit_code: String,
    unit_qty: String,
}
#[derive(sqlx::FromRow)]
struct Head {
    status: String,
    version: i64,
    doc_no: String,
    partner_id: Uuid,
    business_date: NaiveDate,
    occurred_at: Option<DateTime<Utc>>,
}

fn match_lines<'a>(draft: &[Draft], input: &'a [Actual]) -> Result<BTreeMap<Uuid, &'a Actual>> {
    if draft.len() != input.len() || draft.is_empty() {
        return Err(Error::ReservationMismatch);
    }
    let mut by_res = BTreeMap::new();
    let mut by_id = BTreeMap::new();
    for l in draft {
        by_id.insert(l.id, l.reservation_id);
        by_res
            .entry(l.reservation_id)
            .and_modify(|v| *v = None)
            .or_insert(Some(l.id));
    }
    let mut result = BTreeMap::new();
    for a in input {
        let id = a
            .line_id
            .or_else(|| by_res.get(&a.reservation_id).copied().flatten())
            .ok_or(Error::ReservationMismatch)?;
        if by_id.get(&id) != Some(&a.reservation_id) || result.insert(id, a).is_some() {
            return Err(Error::ReservationMismatch);
        }
    }
    Ok(result)
}

async fn lock_stock(db: &mut PgConnection, org: Uuid, map: &BTreeMap<Uuid, Source>) -> Result<()> {
    let ids = map.values().map(|s| s.lot_id).collect::<Vec<_>>();
    sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE")
        .bind(org)
        .bind(ids)
        .fetch_all(&mut *db)
        .await?;
    for (wh, sku) in map
        .values()
        .map(|s| (s.warehouse_id, s.sku_id))
        .collect::<BTreeSet<_>>()
    {
        lock_scope(db, org, wh, sku).await?;
    }
    let buckets = map.values().map(|s| s.bucket_id).collect::<Vec<_>>();
    sqlx::query(
        "SELECT id FROM stock_balance WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE",
    )
    .bind(org)
    .bind(buckets)
    .fetch_all(&mut *db)
    .await?;
    let ids = map.keys().copied().collect::<Vec<_>>();
    sqlx::query("SELECT id FROM reservation WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE")
        .bind(org)
        .bind(ids)
        .fetch_all(db)
        .await?;
    Ok(())
}

// Check the combined picks for this reservation before consuming any of them.
struct Shipment<'a> {
    org: Uuid,
    member: Uuid,
    trade: &'a Trade,
    head: &'a Head,
}
impl Shipment<'_> {
    async fn prepare(
        &self,
        db: &mut PgConnection,
        s: &Source,
        line_id: Uuid,
        quantities: &[&str],
    ) -> Result<()> {
        let (recalled,dates_ok,active):(bool,bool,bool)=sqlx::query_as("SELECT lot.recall_status='blocked',
            NOT sku.expiry_required OR (lot.verified_at IS NOT NULL AND lot.expires_on-greatest($3::date,
            ($4::timestamptz AT TIME ZONE w.timezone)::date,($5::timestamptz AT TIME ZONE w.timezone)::date)>=greatest($6,sku.min_ship_days)),
            r.state='active' AND r.expires_at>$4 AND b.quality='qualified'
            FROM reservation r JOIN stock_balance b ON (r.org_id,r.bucket_id)=(b.org_id,b.id)
            JOIN lot ON (lot.org_id,lot.id)=(r.org_id,r.lot_id) JOIN sku ON (sku.org_id,sku.id)=(r.org_id,r.sku_id)
            JOIN warehouse w ON (w.org_id,w.id)=(r.org_id,r.warehouse_id) WHERE r.org_id=$1 AND r.id=$2")
            .bind(self.org).bind(s.id).bind(s.delivery_on).bind(self.trade.time).bind(self.head.occurred_at).bind(s.min_remaining_days).fetch_one(&mut *db).await?;
        if recalled {
            return Err(Error::LotRecalled(line_id, s.lot_id));
        }
        if !dates_ok {
            return Err(Error::LotExpired(line_id, s.lot_id));
        }
        if !active {
            return Err(Error::ReservationMismatch);
        }
        let (shortage,fits):(Option<String>,bool)=sqlx::query_as("WITH planned AS (SELECT sum(q::numeric) AS qty FROM unnest($3::text[]) q),
            missing AS (SELECT greatest(p.qty-(r.allocated-r.shipped-r.released),0) AS qty FROM reservation r,planned p WHERE r.org_id=$1 AND r.id=$2)
            SELECT nullif(m.qty,0)::text, m.qty<=b.on_hand-b.reserved AND m.qty<=l.ordered-l.shipped-l.closed-coalesce((
                SELECT sum(a.allocated-a.shipped-a.released) FROM reservation a WHERE a.org_id=l.org_id AND a.sales_line_id=l.id AND a.state IN ('active','pending_realloc')),0)
            FROM missing m, reservation r JOIN stock_balance b ON (b.org_id,b.id)=(r.org_id,r.bucket_id)
            JOIN sales_order_line l ON (l.org_id,l.id)=(r.org_id,r.sales_line_id) WHERE r.org_id=$1 AND r.id=$2")
            .bind(self.org).bind(s.id).bind(quantities).fetch_one(&mut *db).await?;
        if let Some(qty) = shortage {
            if !s.weighed || !fits {
                return Err(Error::Insufficient);
            }
            sqlx::query("UPDATE stock_balance SET reserved=reserved+$3::text::qty WHERE org_id=$1 AND id=$2").bind(self.org).bind(s.bucket_id).bind(&qty).execute(&mut *db).await?;
            sqlx::query("UPDATE reservation SET allocated=allocated+$3::text::qty,version=version+1 WHERE org_id=$1 AND id=$2").bind(self.org).bind(s.id).bind(&qty).execute(&mut *db).await?;
            sqlx::query("INSERT INTO reservation_event(org_id,id,reservation_id,kind,quantity,actor_ref,reason,occurred_at)
                VALUES($1,$2,$3,'allocate',$4::text::qty,$5,'shipment_weight_adjustment',$6)").bind(self.org).bind(Uuid::now_v7()).bind(s.id)
                .bind(qty).bind(self.member.to_string()).bind(self.trade.time).execute(db).await?;
        }
        Ok(())
    }
    async fn issue(
        &self,
        db: &mut PgConnection,
        l: &Draft,
        a: &Actual,
        s: &Source,
    ) -> Result<Value> {
        let qty = &a.actual_qty;
        let units = a
            .unit_qty
            .as_deref()
            .or_else(|| (l.unit_code != s.base_unit).then_some(l.unit_qty.as_str()));
        let (_, units, _) = s.quantities(Some(&l.unit_code), units, qty)?;
        let cost: i64 = sqlx::query_scalar(include_str!("../issue_cost.sql"))
            .bind(self.org)
            .bind(s.bucket_id)
            .bind(self.trade.id)
            .bind(qty)
            .bind(true)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Insufficient)?;
        let amount: i64 = sqlx::query_scalar(include_str!("ship_quantity.sql"))
            .bind(self.org)
            .bind(s.sales_line_id)
            .bind(qty)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Insufficient)?;
        sqlx::query("UPDATE reservation SET shipped=shipped+$3::text::qty,version=version+1,state=CASE WHEN allocated=released+shipped+$3::text::qty
            THEN 'consumed' ELSE 'active' END WHERE org_id=$1 AND id=$2").bind(self.org).bind(s.id).bind(qty).execute(&mut *db).await?;
        sqlx::query("INSERT INTO reservation_event(org_id,id,reservation_id,kind,quantity,posting_id,actor_ref,occurred_at)
            VALUES($1,$2,$3,'ship',$4::text::qty,$5,$6,$7)").bind(self.org).bind(Uuid::now_v7()).bind(s.id).bind(qty).bind(self.trade.id)
            .bind(self.member.to_string()).bind(self.trade.time).execute(&mut *db).await?;
        sqlx::query("UPDATE stock_doc_line SET base_qty=$3::text::qty,unit_qty=$4::text::qty WHERE org_id=$1 AND id=$2")
            .bind(self.org).bind(l.id).bind(qty).bind(units).execute(&mut *db).await?;
        sqlx::query("INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
            VALUES($1,$2,$3,$4,$5,1,$6,$7,'qualified',$8,$9,-($10::text::qty),-($11::bigint),$12)").bind(self.org).bind(Uuid::now_v7()).bind(self.trade.id)
            .bind(self.trade.doc).bind(l.id).bind(s.bucket_id).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).bind(qty).bind(cost).bind(self.trade.time).execute(&mut *db).await?;
        sqlx::query("INSERT INTO trade_line(org_id,doc_line_id,posting_id,doc_id,sales_line_id,base_qty,net_price_per_base,amount_minor,cost_minor)
            SELECT $1,$2,$3,$4,id,$6::text::qty,net_price_per_base,$7,$8 FROM sales_order_line WHERE org_id=$1 AND id=$5").bind(self.org)
            .bind(l.id).bind(self.trade.id).bind(self.trade.doc).bind(s.sales_line_id).bind(qty).bind(amount).bind(cost).execute(&mut *db).await?;
        sqlx::query("INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality) VALUES($1,$2,$3,$4,$5,'qualified')
            ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date) DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at")
            .bind(self.org).bind(self.head.business_date).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).execute(db).await?;
        Ok(
            json!({"line_id":l.id,"order_line_id":s.sales_line_id,"amount_minor":amount.to_string(),"cost_minor":cost.to_string()}),
        )
    }
}
pub async fn post(pool: &PgPool, cmd: Command<'_>, doc: Uuid, input: Post) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let reply = post_in(&mut tx, &cmd, doc, input, None).await?;
    tx.commit().await?;
    Ok(reply)
}
pub(crate) async fn post_in(
    db: &mut PgConnection,
    cmd: &Command<'_>,
    doc: Uuid,
    input: Post,
    replaced: Option<crate::trade::RejectedSource>,
) -> Result<Value> {
    if input.expected_version < 1 || input.lines.is_empty() {
        return Err(Error::Invalid);
    }
    let member = cmd.require_role(db, "warehouse_operator").await?;
    let head:Head=sqlx::query_as("SELECT status,version,doc_no,partner_id,business_date,occurred_at FROM stock_doc WHERE org_id=$1 AND id=$2 AND kind='shipment' FOR UPDATE")
        .bind(cmd.org).bind(doc).fetch_optional(&mut *db).await?.ok_or(Error::Hidden)?;
    let draft:Vec<Draft>=sqlx::query_as("SELECT l.id,l.warehouse_id,l.sku_id,l.lot_id,ss.reservation_id,l.unit_code,l.unit_qty::text FROM stock_doc_line l
        JOIN shipment_source ss ON (ss.org_id,ss.doc_line_id)=(l.org_id,l.id) WHERE l.org_id=$1 AND l.doc_id=$2 ORDER BY l.line_no FOR UPDATE OF l,ss")
        .bind(cmd.org).bind(doc).fetch_all(&mut *db).await?;
    let mut warehouses = draft.iter().map(|l| l.warehouse_id).collect();
    cmd.authorize_warehouses(db, member, &mut warehouses, false)
        .await
        .map_err(Error::hide_denied)?;
    if replaced.is_none()
        && let Some(reply) = cmd
            .claim(db, member, "shipment.post", doc, &digest(&(doc, &input)))
            .await?
    {
        return Ok(reply);
    }
    if head.version != input.expected_version {
        return Err(Error::Version);
    }
    if head.status != "draft" {
        return Err(Error::State);
    }
    let picks = match_lines(&draft, &input.lines)?;
    let ids = draft.iter().map(|l| l.reservation_id).collect::<Vec<_>>();
    let map = sources(db, cmd.org, &ids).await?;
    let (partner, due) = terms(&map)?;
    if partner != head.partner_id {
        return Err(Error::State);
    }
    let mut planned: BTreeMap<Uuid, (Uuid, Vec<&str>)> = BTreeMap::new();
    for l in &draft {
        let a = picks[&l.id];
        let s = &map[&l.reservation_id];
        if (l.warehouse_id, l.sku_id, l.lot_id) != (s.warehouse_id, s.sku_id, s.lot_id) {
            return Err(Error::ReservationMismatch);
        }
        s.scan(a.lot_id, a.serial_no.as_deref(), true)?;
        if psi_domain::positive_or_zero(&a.actual_qty, s.qty_scale as u32) != Ok(true) {
            return Err(Error::Invalid);
        }
        planned
            .entry(s.id)
            .or_insert_with(|| (l.id, Vec::new()))
            .1
            .push(&a.actual_qty);
    }
    lock_stock(db, cmd.org, &map).await?;
    let time = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *db)
        .await?;
    let trade = Trade::new(doc, "shipment", partner, due, time).replacing(replaced);
    let shipment = Shipment {
        org: cmd.org,
        member,
        trade: &trade,
        head: &head,
    };
    for (id, (line, qty)) in planned {
        shipment.prepare(db, &map[&id], line, &qty).await?;
    }
    trade.start(db, cmd.org, member).await?;
    let mut lines = Vec::new();
    for l in &draft {
        lines.push(
            shipment
                .issue(db, l, picks[&l.id], &map[&l.reservation_id])
                .await?,
        );
    }
    let orders = map.values().map(|s| s.order_id).collect::<Vec<_>>();
    sqlx::query("UPDATE sales_order SET version=version+1 WHERE org_id=$1 AND id=ANY($2)")
        .bind(cmd.org)
        .bind(orders)
        .execute(&mut *db)
        .await?;
    trade.seal(db, cmd, lines).await?;
    let reply = json!({"id":doc,"shipment_id":doc,"doc_no":head.doc_no,"status":"posted","posting_id":trade.id,"finance_status":"pending","version":head.version+1});
    if replaced.is_none() {
        cmd.finish(db, member, "shipment.post", doc, 200, &reply)
            .await?;
    }
    Ok(reply)
}
