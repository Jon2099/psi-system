use crate::command::{Error, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub lot_id: Option<Uuid>,
    pub internal_no: Option<String>,
    pub producer_id: Option<Uuid>,
    pub supplier_lot_no: Option<String>,
    pub produced_on: Option<NaiveDate>,
    pub expires_on: Option<NaiveDate>,
    pub serial_no: Option<String>,
}

impl Identity {
    pub(crate) fn key(&self, mode: &str, expiry_required: bool) -> Result<&str> {
        let batch = self.producer_id.is_some()
            || self.supplier_lot_no.is_some()
            || self.produced_on.is_some()
            || self.expires_on.is_some();
        match mode {
            "quantity"
                if !batch
                    && self.internal_no.is_none()
                    && self.serial_no.is_none()
                    && self.lot_id.is_none() =>
            {
                Ok("quantity")
            }
            "serial" if !batch && self.internal_no.is_none() && self.lot_id.is_none() => self
                .serial_no
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or(Error::Invalid),
            "lot"
                if self.serial_no.is_none()
                    && !(self.lot_id.is_some() && self.internal_no.is_some()) =>
            {
                if self
                    .produced_on
                    .zip(self.expires_on)
                    .is_some_and(|(p, e)| e < p)
                    || (!expiry_required && self.expires_on.is_some())
                {
                    return Err(Error::Invalid);
                }
                match self.lot_id {
                    Some(_) => Ok(""),
                    None => self
                        .internal_no
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or(Error::Invalid),
                }
            }
            _ => Err(Error::Invalid),
        }
    }

    pub(crate) async fn resolve(
        &self,
        db: &mut PgConnection,
        org: Uuid,
        sku: Uuid,
        mode: &str,
        key: &str,
        arrival: DateTime<Utc>,
    ) -> Result<Uuid> {
        if let Some(id) = self.producer_id {
            let exists:Option<Uuid>=sqlx::query_scalar("SELECT id FROM partner WHERE org_id=$1 AND id=$2 AND enabled AND is_producer FOR SHARE")
                .bind(org).bind(id).fetch_optional(&mut *db).await?;
            if exists.is_none() {
                return Err(Error::Invalid);
            }
        }
        let id = if let Some(id) = self.lot_id {
            id
        } else {
            // An insert conflict may be the per-SKU quantity identity with a historical internal number.
            let inserted:Option<Uuid>=sqlx::query_scalar("INSERT INTO lot(org_id,id,sku_id,tracking_mode,internal_no,producer_id,supplier_lot_no,produced_on,expires_on,label_snapshot,first_received_at)
                VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING RETURNING id")
                .bind(org).bind(Uuid::now_v7()).bind(sku).bind(mode).bind(key)
                .bind(self.producer_id).bind(&self.supplier_lot_no).bind(self.produced_on).bind(self.expires_on)
                .bind(json!({"producer_id":self.producer_id,"supplier_lot_no":self.supplier_lot_no,"produced_on":self.produced_on,"expires_on":self.expires_on}))
                .bind(arrival).fetch_optional(&mut *db).await?;
            if let Some(id) = inserted {
                id
            } else {
                sqlx::query_scalar("SELECT id FROM lot WHERE org_id=$1 AND sku_id=$2 AND tracking_mode=$3 AND (tracking_mode='quantity' OR internal_no=$4)")
                .bind(org).bind(sku).bind(mode).bind(key).fetch_optional(&mut *db).await?.ok_or(Error::State)?
            }
        };
        let matches:Option<bool>=sqlx::query_scalar("SELECT (($9 AND $4::uuid IS NULL) OR producer_id IS NOT DISTINCT FROM $4)
            AND (($9 AND $5::text IS NULL) OR supplier_lot_no IS NOT DISTINCT FROM $5)
            AND (($9 AND $6::date IS NULL) OR produced_on IS NOT DISTINCT FROM $6) AND (($9 AND $7::date IS NULL) OR expires_on IS NOT DISTINCT FROM $7)
            FROM lot WHERE org_id=$1 AND id=$2 AND sku_id=$3 AND tracking_mode=$8 FOR UPDATE")
            .bind(org).bind(id).bind(sku).bind(self.producer_id).bind(&self.supplier_lot_no).bind(self.produced_on)
            .bind(self.expires_on).bind(mode).bind(self.lot_id.is_some()).fetch_optional(db).await?;
        match matches {
            Some(true) => Ok(id),
            Some(false) => Err(Error::State),
            None => Err(Error::Hidden),
        }
    }
}
