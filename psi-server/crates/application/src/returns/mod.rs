pub mod custody;
mod post;
use crate::command::{Command, Error, Result};
use chrono::NaiveDate;
pub(crate) use post::LockedDoc;
pub use post::post;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Kind {
    Sales,
    Purchase,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sales => "sales_return",
            Self::Purchase => "purchase_return",
        }
    }
    fn original(self) -> &'static str {
        match self {
            Self::Sales => "shipment",
            Self::Purchase => "receipt",
        }
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub business_date: NaiveDate,
    pub reason: Option<String>,
    pub evidence_ref: Option<String>,
    pub lines: Vec<Line>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub original_line_id: Uuid,
    pub warehouse_id: Uuid,
    pub sku_id: Uuid,
    pub lot_id: Option<Uuid>,
    pub serial_no: Option<String>,
    pub bucket_id: Option<Uuid>,
    pub base_qty: Option<String>,
    pub unit_code: Option<String>,
    pub unit_qty: Option<String>,
    pub quality: Option<String>,
}
#[derive(sqlx::FromRow)]
struct Source {
    id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    tracking_mode: String,
    internal_no: String,
    unit_code: String,
    ratio: Option<String>,
    base_unit: String,
    qty_scale: i16,
    sku_description: String,
    partner_id: Uuid,
    due_on: NaiveDate,
    sales_line_id: Option<Uuid>,
    purchase_line_id: Option<Uuid>,
    eligible: bool,
}
#[derive(sqlx::FromRow)]
struct Portion {
    qty: String,
    amount: i64,
    cost: i64,
}
struct Measure<'a> {
    code: &'a str,
    units: &'a str,
    base: Option<&'a str>,
    ratio: Option<&'a str>,
    packed: bool,
}
impl Source {
    fn measure<'a>(&'a self, l: &'a Line) -> Result<Measure<'a>> {
        let code = l.unit_code.as_deref().unwrap_or(&self.base_unit);
        let original = code == self.unit_code;
        if !original && code != self.base_unit {
            return Err(Error::Invalid);
        }
        let packed = original && code != self.base_unit && self.ratio.is_some();
        let base = l.base_qty.as_deref();
        if let Some(q) = base {
            if psi_domain::positive_or_zero(q, self.qty_scale as u32) != Ok(true) {
                return Err(Error::Invalid);
            }
        } else if !packed {
            return Err(Error::Invalid);
        }
        let units = l
            .unit_qty
            .as_deref()
            .or_else(|| (code == self.base_unit).then_some(base).flatten())
            .ok_or(Error::Invalid)?;
        if psi_domain::positive_or_zero(units, 6) != Ok(true) {
            return Err(Error::Invalid);
        }
        if code == self.base_unit
            && psi_domain::positive_or_zero(units, self.qty_scale as u32) != Ok(true)
        {
            return Err(Error::Invalid);
        }
        let ratio = if code == self.base_unit {
            Some("1")
        } else {
            self.ratio.as_deref()
        };
        if !packed {
            psi_domain::order_amounts(
                units,
                base.ok_or(Error::Invalid)?,
                "0",
                ratio,
                self.qty_scale as u32,
            )
            .map_err(|_| Error::Invalid)?;
        }
        Ok(Measure {
            code,
            units,
            base,
            ratio,
            packed,
        })
    }
    fn identify(&self, line: &Line) -> Result<()> {
        if self.warehouse_id != line.warehouse_id || self.sku_id != line.sku_id {
            return Err(Error::Hidden);
        }
        match self.tracking_mode.as_str() {
            "quantity" if line.lot_id.is_none() && line.serial_no.is_none() => Ok(()),
            "lot" if line.lot_id == Some(self.lot_id) && line.serial_no.is_none() => Ok(()),
            "serial"
                if line.lot_id.is_none()
                    && line.serial_no.as_deref() == Some(&self.internal_no) =>
            {
                Ok(())
            }
            _ => Err(Error::Invalid),
        }
    }
    async fn portion(
        &self,
        db: &mut PgConnection,
        org: Uuid,
        draft: Option<Uuid>,
        m: &Measure<'_>,
    ) -> Result<Portion> {
        let p: Portion = sqlx::query_as(include_str!("quantity.sql"))
            .bind(org)
            .bind(self.id)
            .bind(draft)
            .bind(m.packed)
            .bind(m.units)
            .bind(m.base)
            .bind(i32::from(self.qty_scale))
            .bind(m.code == self.unit_code)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::ReturnExceeded)?;
        if self.tracking_mode == "serial" && p.qty != "1.000000" {
            return Err(Error::Invalid);
        }
        Ok(p)
    }
}
fn digest(value: &impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(value).expect("serializable return")).to_vec()
}
async fn sources(
    db: &mut PgConnection,
    org: Uuid,
    kind: Kind,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, Source>> {
    // Lock source orders first. A subsequent statement then sees all returns committed by the prior holder.
    let orders=match kind{
        Kind::Sales=>"SELECT o.id FROM sales_order o WHERE o.org_id=$1 AND EXISTS(SELECT FROM sales_order_line l JOIN trade_line t
            ON (t.org_id,t.sales_line_id)=(l.org_id,l.id) WHERE l.org_id=o.org_id AND l.order_id=o.id AND t.doc_line_id=ANY($2)) ORDER BY o.id FOR UPDATE",
        Kind::Purchase=>"SELECT o.id FROM purchase_order o WHERE o.org_id=$1 AND EXISTS(SELECT FROM purchase_order_line l JOIN trade_line t
            ON (t.org_id,t.purchase_line_id)=(l.org_id,l.id) WHERE l.org_id=o.org_id AND l.order_id=o.id AND t.doc_line_id=ANY($2)) ORDER BY o.id FOR UPDATE",
    };
    sqlx::query(orders)
        .bind(org)
        .bind(ids)
        .fetch_all(&mut *db)
        .await?;
    let rows=sqlx::query_as::<_,Source>("SELECT l.id,l.warehouse_id,l.sku_id,l.lot_id,l.tracking_mode,lot.internal_no,l.unit_code,l.base_per_unit::text AS ratio,
        s.base_unit,s.qty_scale,l.sku_description,h.partner_id,h.due_on,t.sales_line_id,t.purchase_line_id,
        NOT EXISTS(SELECT FROM reversal_source x WHERE x.org_id=l.org_id AND x.original_line_id=l.id AND x.effective_posting_id IS NOT NULL)
        AND NOT EXISTS(SELECT FROM reversal_request r WHERE r.org_id=h.org_id AND r.original_posting_id=h.posting_id AND r.state IN ('acquiring','held','cancelling')) AS eligible
        FROM stock_doc_line l JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
        JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id) JOIN trade_posting h ON (h.org_id,h.posting_id)=(t.org_id,t.posting_id)
        JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id) JOIN lot ON (lot.org_id,lot.id)=(l.org_id,l.lot_id)
        WHERE l.org_id=$1 AND l.id=ANY($2) AND d.kind=$3 AND d.status='posted' ORDER BY l.id FOR UPDATE OF l FOR SHARE OF s")
        .bind(org).bind(ids).bind(kind.original()).fetch_all(db).await?;
    let map: BTreeMap<_, _> = rows.into_iter().map(|s| (s.id, s)).collect();
    if ids.iter().any(|id| !map.contains_key(id)) {
        return Err(Error::Hidden);
    }
    Ok(map)
}
fn terms(map: &BTreeMap<Uuid, Source>) -> Result<(Uuid, NaiveDate)> {
    let first = map.values().next().ok_or(Error::Invalid)?;
    if map.values().any(|s| !s.eligible) {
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
pub async fn create(pool: &PgPool, cmd: Command<'_>, kind: Kind, input: Create) -> Result<Value> {
    if !(1..=1000).contains(&input.lines.len()) {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let mut warehouses = input.lines.iter().map(|l| l.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await?;
    let id = Uuid::now_v7();
    let action = format!("{}.create", kind.name());
    if let Some(reply) = cmd
        .claim(&mut tx, member, &action, id, &digest(&(kind, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    let no = write_draft(&mut tx, cmd.org, member, kind, id, &input).await?;
    let reply = json!({"id":id,"doc_no":no,"status":"draft","version":1});
    cmd.finish(&mut tx, member, &action, id, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

pub(crate) async fn write_draft(
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    kind: Kind,
    id: Uuid,
    input: &Create,
) -> Result<String> {
    let ids = input
        .lines
        .iter()
        .map(|l| l.original_line_id)
        .collect::<Vec<_>>();
    let map = sources(db, org, kind, &ids).await?;
    for l in &input.lines {
        map[&l.original_line_id].identify(l)?;
    }
    let (partner, _) = terms(&map)?;
    let prefix = if kind == Kind::Sales { "SR" } else { "PR" };
    let no = format!("{prefix}-{id}");
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,reason,evidence_ref,partner_id,created_by)
        VALUES($1,$2,$3,$4,'draft',$5,$6,$7,$8,$9)").bind(org).bind(id).bind(&no).bind(kind.name()).bind(input.business_date)
        .bind(&input.reason).bind(&input.evidence_ref).bind(partner).bind(member).execute(&mut *db).await?;
    for (i, l) in input.lines.iter().enumerate() {
        let s = &map[&l.original_line_id];
        let m = s.measure(l)?;
        let p = s.portion(db, org, Some(id), &m).await?;
        if m.packed
            && let Some(base) = m.base
        {
            let same: bool = sqlx::query_scalar("SELECT $1::text::numeric=$2::text::numeric")
                .bind(base)
                .bind(&p.qty)
                .fetch_one(&mut *db)
                .await?;
            if !same {
                return Err(Error::Invalid);
            }
        }
        let quality = match kind {
            Kind::Sales if l.bucket_id.is_none() => Some(l.quality.as_deref().unwrap_or("pending")),
            Kind::Purchase if l.quality.is_none() && l.bucket_id.is_some() => {
                let found:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM stock_balance WHERE org_id=$1 AND id=$2 AND warehouse_id=$3 AND sku_id=$4 AND lot_id=$5)")
                    .bind(org).bind(l.bucket_id).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).fetch_one(&mut *db).await?;
                if !found {
                    return Err(Error::Invalid);
                }
                None
            }
            _ => return Err(Error::Invalid),
        };
        if quality.is_some_and(|q| !matches!(q, "pending" | "quarantined")) {
            return Err(Error::Invalid);
        }
        let line = Uuid::now_v7();
        sqlx::query("INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,tracking_mode,sku_description,unit_code,unit_qty,base_per_unit,base_qty,target_quality,quality_reason)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11::text::qty,$12::text::qty,$13::text::qty,$14,$15)").bind(org).bind(line).bind(id)
            .bind(i32::try_from(i+1).map_err(|_|Error::Invalid)?).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).bind(&s.tracking_mode)
            .bind(&s.sku_description).bind(m.code).bind(m.units).bind(m.ratio).bind(p.qty).bind(quality).bind(quality.map(|_|"sales_return")).execute(&mut *db).await?;
        sqlx::query("INSERT INTO return_source(org_id,doc_line_id,original_line_id,warehouse_id,sku_id,lot_id,bucket_id) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(org).bind(line).bind(s.id).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).bind(l.bucket_id).execute(&mut *db).await?;
    }
    Ok(no)
}
