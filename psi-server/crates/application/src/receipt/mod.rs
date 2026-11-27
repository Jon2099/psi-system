mod draft;
mod post;
pub use draft::{Create, Line, create};
pub(crate) use draft::{validate, write_draft};
pub use post::post;
pub(crate) use post::post_in;

use crate::command::{Error, Result};
use chrono::NaiveDate;
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Source {
    id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    partner_id: Uuid,
    due_on: NaiveDate,
    status: String,
    description: String,
    qty_scale: i16,
    tracking_mode: String,
    base_unit: String,
    unit_code: String,
    ratio: Option<String>,
    enabled: bool,
    expiry_required: bool,
}

async fn lock_sources(
    db: &mut PgConnection,
    org: Uuid,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, Source>> {
    sqlx::query("SELECT id FROM purchase_order WHERE org_id=$1 AND id IN
        (SELECT order_id FROM purchase_order_line WHERE org_id=$1 AND id=ANY($2)) ORDER BY id FOR UPDATE")
        .bind(org).bind(ids).fetch_all(&mut *db).await?;
    let rows=sqlx::query_as::<_,Source>("SELECT l.id,l.warehouse_id,l.sku_id,o.partner_id,o.due_on,o.status,
        l.sku_description AS description,s.qty_scale,s.tracking_mode,s.base_unit,l.unit_code,l.base_per_unit::text AS ratio,
        s.enabled,s.expiry_required FROM purchase_order_line l JOIN purchase_order o ON (o.org_id,o.id)=(l.org_id,l.order_id)
        JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
        WHERE l.org_id=$1 AND l.id=ANY($2) ORDER BY l.id FOR UPDATE OF l FOR SHARE OF s")
        .bind(org).bind(ids).fetch_all(&mut *db).await?;
    let sources: BTreeMap<_, _> = rows.into_iter().map(|s| (s.id, s)).collect();
    if ids.iter().any(|id| !sources.contains_key(id)) {
        return Err(Error::Hidden);
    }
    Ok(sources)
}

fn terms(sources: &BTreeMap<Uuid, Source>) -> Result<(Uuid, NaiveDate)> {
    let first = sources.values().next().ok_or(Error::Invalid)?;
    if sources
        .values()
        .any(|s| s.status != "confirmed" || !s.enabled)
    {
        return Err(Error::State);
    }
    if sources
        .values()
        .any(|s| s.partner_id != first.partner_id || s.due_on != first.due_on)
    {
        return Err(Error::Invalid);
    }
    Ok((first.partner_id, first.due_on))
}
