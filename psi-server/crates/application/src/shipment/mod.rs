mod post;
use crate::command::{Command, Error, Result};
use chrono::{DateTime, NaiveDate, Utc};
pub(crate) use post::post_in;
pub use post::{Actual, Post, post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub business_date: NaiveDate,
    pub occurred_at: Option<DateTime<Utc>>,
    pub evidence_ref: Option<String>,
    pub lines: Vec<Line>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub reservation_id: Uuid,
    pub warehouse_id: Uuid,
    pub sku_id: Uuid,
    pub sales_line_id: Option<Uuid>,
    pub base_qty: String,
    pub unit_qty: Option<String>,
    pub unit_code: Option<String>,
    pub lot_id: Option<Uuid>,
    pub serial_no: Option<String>,
}
#[derive(sqlx::FromRow)]
struct Source {
    id: Uuid,
    sales_line_id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    bucket_id: Uuid,
    order_id: Uuid,
    partner_id: Uuid,
    due_on: NaiveDate,
    status: String,
    delivery_on: NaiveDate,
    min_remaining_days: i32,
    sku_description: String,
    base_unit: String,
    unit_code: String,
    ratio: Option<String>,
    tracking_mode: String,
    internal_no: String,
    enabled: bool,
    qty_scale: i16,
    weighed: bool,
}
fn digest(value: &impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(value).expect("serializable shipment")).to_vec()
}
async fn sources(db: &mut PgConnection, org: Uuid, ids: &[Uuid]) -> Result<BTreeMap<Uuid, Source>> {
    sqlx::query("SELECT o.id FROM sales_order o WHERE o.org_id=$1 AND EXISTS(SELECT FROM sales_order_line l
        JOIN reservation r ON (r.org_id,r.sales_line_id)=(l.org_id,l.id) WHERE l.org_id=o.org_id AND l.order_id=o.id AND r.id=ANY($2))
        ORDER BY o.id FOR UPDATE").bind(org).bind(ids).fetch_all(&mut *db).await?;
    sqlx::query("SELECT l.id FROM sales_order_line l WHERE l.org_id=$1 AND EXISTS(SELECT FROM reservation r WHERE
        r.org_id=l.org_id AND r.sales_line_id=l.id AND r.id=ANY($2)) ORDER BY l.id FOR UPDATE")
        .bind(org).bind(ids).fetch_all(&mut *db).await?;
    let rows=sqlx::query_as::<_,Source>("SELECT r.id,r.sales_line_id,r.warehouse_id,r.sku_id,r.lot_id,r.bucket_id,l.order_id,o.partner_id,o.due_on,o.status,
        l.delivery_on,l.min_remaining_days,l.sku_description,s.base_unit,l.unit_code,l.base_per_unit::text AS ratio,s.tracking_mode,lot.internal_no,
        (s.enabled AND w.enabled AND w.kind='saleable') AS enabled,s.qty_scale,
        EXISTS(SELECT FROM sku_unit u WHERE u.org_id=s.org_id AND u.sku_id=s.id AND u.measure_mode='weighed') AS weighed
        FROM reservation r JOIN sales_order_line l ON (l.org_id,l.id)=(r.org_id,r.sales_line_id)
        JOIN sales_order o ON (o.org_id,o.id)=(l.org_id,l.order_id)
        JOIN sku s ON (s.org_id,s.id)=(r.org_id,r.sku_id) JOIN warehouse w ON (w.org_id,w.id)=(r.org_id,r.warehouse_id)
        JOIN lot ON (lot.org_id,lot.id)=(r.org_id,r.lot_id)
        WHERE r.org_id=$1 AND r.id=ANY($2) ORDER BY s.id,w.id,r.id FOR SHARE OF s,w")
        .bind(org).bind(ids).fetch_all(db).await?;
    let map: BTreeMap<_, _> = rows.into_iter().map(|s| (s.id, s)).collect();
    if ids.iter().any(|id| !map.contains_key(id)) {
        return Err(Error::Hidden);
    }
    Ok(map)
}
impl Source {
    fn scan(&self, lot: Option<Uuid>, serial: Option<&str>, required: bool) -> Result<()> {
        match self.tracking_mode.as_str() {
            "quantity" if lot.is_none() && serial.is_none() => Ok(()),
            "lot" if serial.is_none() => match lot {
                None if !required => Ok(()),
                Some(id) if id == self.lot_id => Ok(()),
                _ => Err(Error::ReservationMismatch),
            },
            "serial" if lot.is_none() => match serial {
                None if !required => Ok(()),
                Some(sn) if sn == self.internal_no => Ok(()),
                _ => Err(Error::ReservationMismatch),
            },
            _ => Err(Error::Invalid),
        }
    }
    fn quantities<'a>(
        &'a self,
        code: Option<&'a str>,
        units: Option<&'a str>,
        qty: &'a str,
    ) -> Result<(&'a str, &'a str, Option<&'a str>)> {
        let unit = code.unwrap_or(&self.base_unit);
        let ratio = if unit == self.base_unit {
            Some("1")
        } else if unit == self.unit_code {
            self.ratio.as_deref()
        } else {
            return Err(Error::Invalid);
        };
        let units = units
            .or_else(|| (unit == self.base_unit).then_some(qty))
            .ok_or(Error::Invalid)?;
        psi_domain::order_amounts(units, qty, "0", ratio, self.qty_scale as u32)
            .map_err(|_| Error::Invalid)?;
        if self.tracking_mode == "serial" && qty.trim_start_matches('0') != "1" {
            return Err(Error::Invalid);
        }
        Ok((unit, units, ratio))
    }
}
fn terms(map: &BTreeMap<Uuid, Source>) -> Result<(Uuid, NaiveDate)> {
    let first = map.values().next().ok_or(Error::Invalid)?;
    if map.values().any(|s| !s.enabled || s.status != "confirmed") {
        return Err(Error::State);
    }
    if map
        .values()
        .any(|s| s.partner_id != first.partner_id || s.due_on != first.due_on)
    {
        return Err(Error::Invalid);
    }
    Ok((first.partner_id, first.due_on))
}
pub async fn create(db: &PgPool, cmd: Command<'_>, input: Create) -> Result<Value> {
    validate(&input)?;
    let mut tx = db.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let mut warehouses = input.lines.iter().map(|l| l.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await?;
    let id = Uuid::now_v7();
    if let Some(reply) = cmd
        .claim(&mut tx, member, "shipment.create", id, &digest(&input))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    let no = write_draft(&mut tx, cmd.org, member, id, &input).await?;
    let reply = json!({"id":id,"shipment_id":id,"doc_no":no,"status":"draft","version":1});
    cmd.finish(&mut tx, member, "shipment.create", id, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

pub(crate) fn validate(input: &Create) -> Result<()> {
    if input.lines.is_empty()
        || input.occurred_at.is_some_and(|t| {
            t > Utc::now()
                || input
                    .evidence_ref
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .is_empty()
        })
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(crate) async fn write_draft(
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    id: Uuid,
    input: &Create,
) -> Result<String> {
    let ids = input
        .lines
        .iter()
        .map(|l| l.reservation_id)
        .collect::<Vec<_>>();
    let map = sources(db, org, &ids).await?;
    let mut serials = BTreeSet::new();
    for line in &input.lines {
        let s = &map[&line.reservation_id];
        if s.warehouse_id != line.warehouse_id || s.sku_id != line.sku_id {
            return Err(Error::Hidden);
        }
        if line.sales_line_id.is_some_and(|id| id != s.sales_line_id) {
            return Err(Error::ReservationMismatch);
        }
        s.scan(line.lot_id, line.serial_no.as_deref(), false)?;
        if s.tracking_mode == "serial" && !serials.insert(s.lot_id) {
            return Err(Error::SerialConflict);
        }
    }
    let (partner, _) = terms(&map)?;
    let no = format!("SH-{id}");
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,occurred_at,evidence_ref,partner_id,created_by)
        VALUES($1,$2,$3,'shipment','draft',$4,$5,$6,$7,$8)").bind(org).bind(id).bind(&no).bind(input.business_date)
        .bind(input.occurred_at).bind(&input.evidence_ref).bind(partner).bind(member).execute(&mut *db).await?;
    for (index, l) in input.lines.iter().enumerate() {
        let s = &map[&l.reservation_id];
        let (unit, units, ratio) =
            s.quantities(l.unit_code.as_deref(), l.unit_qty.as_deref(), &l.base_qty)?;
        let line = Uuid::now_v7();
        sqlx::query("INSERT INTO stock_doc_line(org_id,doc_id,id,line_no,warehouse_id,sku_id,lot_id,sku_description,tracking_mode,base_qty,unit_code,unit_qty,base_per_unit)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::text::qty,$11,$12::text::qty,$13::text::qty)").bind(org).bind(id).bind(line)
            .bind(i32::try_from(index+1).map_err(|_|Error::Invalid)?).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).bind(&s.sku_description)
            .bind(&s.tracking_mode).bind(&l.base_qty).bind(unit).bind(units).bind(ratio).execute(&mut *db).await?;
        sqlx::query("INSERT INTO shipment_source(org_id,doc_line_id,reservation_id,warehouse_id,sku_id,lot_id) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(org).bind(line).bind(s.id).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).execute(&mut *db).await?;
    }
    Ok(no)
}
