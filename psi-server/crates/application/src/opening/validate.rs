use super::{Head, Stored};
use crate::{command::Result, identity::Identity};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Line {
    pub warehouse_id: Uuid,
    pub sku_id: Uuid,
    pub unit_code: String,
    pub unit_qty: String,
    pub base_qty: String,
    pub quality: String,
    pub input_value_minor: String,
    pub reason: Option<String>,
    pub zero_value_reason: Option<String>,
    pub evidence_ref: Option<String>,
    pub supplier_id: Option<Uuid>,
    pub date_source: Option<String>,
    pub date_rule_version: Option<i32>,
    pub base_per_unit: Option<String>,
    #[serde(flatten)]
    pub identity: Identity,
}
#[derive(Debug, sqlx::FromRow, Serialize)]
pub(super) struct Master {
    pub tracking_mode: String,
    pub expiry_required: bool,
    pub qty_scale: i16,
    pub ratio: Option<String>,
    pub base_unit: String,
    pub description: String,
    pub rule_version: i32,
    pub warehouse_kind: String,
    #[serde(skip)]
    pub today: NaiveDate,
}
#[derive(Debug, sqlx::FromRow, Serialize)]
struct Existing {
    id: Uuid,
    producer_id: Option<Uuid>,
    supplier_lot_no: Option<String>,
    produced_on: Option<NaiveDate>,
    expires_on: Option<NaiveDate>,
    recall_status: String,
    verified_at: Option<DateTime<Utc>>,
}
pub(super) struct Prepared {
    pub line: Line,
    pub master: Master,
    pub value: i64,
    pub facts: Value,
}
type Outcome = std::result::Result<Prepared, &'static str>;
#[derive(Default)]
pub(super) struct Checks {
    serials: BTreeSet<(Uuid, String)>,
    labels: BTreeMap<(Uuid, String), Identity>,
}
impl Checks {
    pub(super) async fn row(
        &mut self,
        db: &mut PgConnection,
        org: Uuid,
        head: &Head,
        row: &Stored,
    ) -> Result<Outcome> {
        let Ok(line) = serde_json::from_value::<Line>(row.payload.clone()) else {
            return Ok(Err("INVALID_ROW"));
        };
        let wh = line.warehouse_id;
        let sku = line.sku_id;
        let master:Option<Master>=sqlx::query_as("SELECT s.tracking_mode,s.base_unit,s.expiry_required,s.qty_scale,s.rule_version,
            concat_ws(' ',s.name,s.specification) AS description,u.base_per_unit::text AS ratio,w.kind AS warehouse_kind,
            greatest($5::date,(clock_timestamp() AT TIME ZONE w.timezone)::date) AS today
            FROM sku s JOIN sku_unit u ON (u.org_id,u.sku_id)=(s.org_id,s.id) JOIN warehouse w ON w.org_id=s.org_id
            WHERE s.org_id=$1 AND s.id=$2 AND u.unit_code=$3 AND w.id=$4 AND s.enabled AND w.enabled AND NOT w.system_managed
            FOR SHARE OF s,u,w").bind(org).bind(sku).bind(&line.unit_code).bind(wh).bind(head.business_date).fetch_optional(&mut *db).await?;
        let Some(master) = master else {
            return Ok(Err("SKU_UNIT_OR_WAREHOUSE_INVALID"));
        };
        if master.warehouse_kind == "transit"
            || (master.warehouse_kind == "quarantine" && line.quality != "quarantined")
            || !matches!(
                line.quality.as_str(),
                "pending" | "qualified" | "quarantined"
            )
        {
            return Ok(Err("INVALID_QUALITY"));
        }
        let amount = line
            .input_value_minor
            .parse::<i64>()
            .ok()
            .filter(|_| line.input_value_minor.bytes().all(|c| c.is_ascii_digit()));
        let Some(value) = amount else {
            return Ok(Err("INVALID_VALUE"));
        };
        if value == 0
            && !matches!(
                line.zero_value_reason.as_deref(),
                Some("gift" | "pending_scrap")
            )
        {
            return Ok(Err("ZERO_VALUE_REASON_REQUIRED"));
        }
        if psi_domain::order_amounts(
            &line.unit_qty,
            &line.base_qty,
            "0",
            master.ratio.as_deref(),
            master.qty_scale as u32,
        )
        .is_err()
        {
            return Ok(Err("INVALID_QUANTITY_OR_CONVERSION"));
        }
        if master.ratio.is_some()
            && line.unit_code != master.base_unit
            && line.base_per_unit.is_none()
        {
            return Ok(Err("INVALID_CONVERSION"));
        }
        if let Some(raw) = &line.base_per_unit {
            if psi_domain::positive_or_zero(raw, 6) != Ok(true) || master.ratio.is_none() {
                return Ok(Err("INVALID_CONVERSION"));
            }
            let same: bool = sqlx::query_scalar("SELECT $1::text::numeric=$2::text::numeric")
                .bind(raw)
                .bind(&master.ratio)
                .fetch_one(&mut *db)
                .await?;
            if !same {
                return Ok(Err("INVALID_CONVERSION"));
            }
        }
        let identity = &line.identity;
        let Ok(key) = identity.key(&master.tracking_mode, master.expiry_required) else {
            return Ok(Err("INVALID_TRACKING_FIELDS"));
        };
        if master.tracking_mode == "serial"
            && (line.base_qty.trim_start_matches('0') != "1"
                || !self.serials.insert((sku, key.into())))
        {
            return Ok(Err("INVALID_OR_DUPLICATE_SERIAL"));
        }
        if master.tracking_mode == "lot" && identity.lot_id.is_none() {
            let label = self
                .labels
                .entry((sku, key.into()))
                .or_insert_with(|| identity.clone());
            if label != identity {
                return Ok(Err("CONFLICTING_LOT_LABEL"));
            }
        }
        for (partner, producer) in [(identity.producer_id, true), (line.supplier_id, false)] {
            if let Some(id) = partner {
                let ok: Option<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM partner WHERE org_id=$1 AND id=$2 AND enabled
                    AND CASE WHEN $3 THEN is_producer ELSE is_supplier END FOR SHARE",
                )
                .bind(org)
                .bind(id)
                .bind(producer)
                .fetch_optional(&mut *db)
                .await?;
                if ok.is_none() {
                    return Ok(Err("INVALID_PARTNER"));
                }
            }
        }
        let existing:Option<Existing>=sqlx::query_as("SELECT id,producer_id,supplier_lot_no,produced_on,expires_on,recall_status,verified_at FROM lot
            WHERE org_id=$1 AND sku_id=$2 AND tracking_mode=$3 AND CASE WHEN $4::uuid IS NOT NULL THEN id=$4
            ELSE tracking_mode='quantity' OR internal_no=$5 END").bind(org).bind(sku).bind(&master.tracking_mode).bind(identity.lot_id).bind(key)
            .fetch_optional(&mut *db).await?;
        if existing.is_none() && identity.lot_id.is_some() {
            return Ok(Err("LOT_NOT_FOUND"));
        }
        if let Some(lot) = &existing {
            let strict = identity.lot_id.is_none();
            if master.tracking_mode == "lot"
                && (((strict || identity.producer_id.is_some())
                    && identity.producer_id != lot.producer_id)
                    || ((strict || identity.supplier_lot_no.is_some())
                        && identity.supplier_lot_no != lot.supplier_lot_no)
                    || ((strict || identity.produced_on.is_some())
                        && identity.produced_on != lot.produced_on)
                    || ((strict || identity.expires_on.is_some())
                        && identity.expires_on != lot.expires_on))
            {
                return Ok(Err("CONFLICTING_LOT_LABEL"));
            }
            if lot.recall_status == "blocked" && line.quality != "quarantined" {
                return Ok(Err("LOT_RECALLED"));
            }
            if master.tracking_mode == "serial" {
                let in_stock:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM stock_balance WHERE org_id=$1 AND lot_id=$2 AND on_hand>0)")
                    .bind(org).bind(lot.id).fetch_one(&mut *db).await?;
                if in_stock {
                    return Ok(Err("SERIAL_IN_STOCK"));
                }
            }
        }
        let produced = existing
            .as_ref()
            .and_then(|l| l.produced_on)
            .or(identity.produced_on);
        let expires = existing
            .as_ref()
            .and_then(|l| l.expires_on)
            .or(identity.expires_on);
        if expires.is_some_and(|d| d < master.today)
            && (line.quality != "quarantined"
                || line.reason.as_deref().unwrap_or("").trim().is_empty())
        {
            return Ok(Err("EXPIRED_QUARANTINE_REQUIRED"));
        }
        if master.expiry_required
            && line.quality == "qualified"
            && existing.as_ref().is_none_or(|l| l.verified_at.is_none())
            && (produced.is_none()
                || expires.is_none()
                || !matches!(
                    line.date_source.as_deref(),
                    Some("supplier_label" | "gs1_ai17" | "manual")
                )
                || line.date_rule_version != Some(master.rule_version)
                || line.evidence_ref.as_deref().unwrap_or("").trim().is_empty())
        {
            return Ok(Err("DATE_EVIDENCE_REQUIRED"));
        }
        let facts = json!({"master":master,"lot":existing});
        Ok(Ok(Prepared {
            line,
            master,
            value,
            facts,
        }))
    }
}
