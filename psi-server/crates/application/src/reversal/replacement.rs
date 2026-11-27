use super::{Command, Error, Original, Result};
use crate::{receipt, returns, shipment, trade::RejectedSource};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replacement {
    pub expected_version: i64,
    pub rejected_event_id: Uuid,
    pub corrected: Corrected,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "document",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Corrected {
    Receipt(receipt::Create),
    Shipment(shipment::Create),
    SalesReturn(returns::Create),
    PurchaseReturn(returns::Create),
}

impl Replacement {
    fn anchor(&self, original: Uuid) -> RejectedSource {
        RejectedSource {
            posting_id: original,
            aggregate_version: self.expected_version,
            rejected_event_id: self.rejected_event_id,
        }
    }
    pub(super) fn scope(&self, kind: &str) -> Result<Vec<Uuid>> {
        let scope: Vec<Uuid> = match (&self.corrected, kind) {
            (Corrected::Receipt(i), "receipt") => {
                receipt::validate(i)?;
                i.lines.iter().map(|l| l.warehouse_id).collect()
            }
            (Corrected::Shipment(i), "shipment") => {
                shipment::validate(i)?;
                i.lines.iter().map(|l| l.warehouse_id).collect()
            }
            (Corrected::SalesReturn(i), "sales_return")
            | (Corrected::PurchaseReturn(i), "purchase_return") => {
                i.lines.iter().map(|l| l.warehouse_id).collect()
            }
            _ => return Err(Error::Invalid),
        };
        if !(1..=1000).contains(&scope.len())
            || self.expected_version < 1
            || self.rejected_event_id.is_nil()
        {
            return Err(Error::Invalid);
        }
        Ok(scope)
    }
    pub(super) async fn check(&self, db: &mut PgConnection, org: Uuid, h: &Original) -> Result<()> {
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM current_psi_rejection WHERE
            (org_id,posting_id,aggregate_version,rejection)=($1,$2,$3,$4)) AND NOT EXISTS(SELECT FROM trade_posting
            WHERE org_id=$1 AND supersedes_posting_id=$2)").bind(org).bind(h.id).bind(self.expected_version)
            .bind(self.rejected_event_id).fetch_one(db).await?;
        if !valid {
            return Err(Error::State);
        }
        Ok(())
    }
    pub(super) async fn apply(
        &self,
        db: &mut PgConnection,
        cmd: &Command<'_>,
        member: Uuid,
        correction: Uuid,
        h: &Original,
    ) -> Result<()> {
        let id = Uuid::now_v7();
        let parent = Some(self.anchor(h.id));
        match &self.corrected {
            Corrected::Receipt(i) => {
                receipt::write_draft(db, cmd.org, member, id, i).await?;
                receipt::post_in(db, cmd, id, 1, parent).await?;
            }
            Corrected::Shipment(i) => {
                shipment::write_draft(db, cmd.org, member, id, i).await?;
                let ids: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM stock_doc_line WHERE org_id=$1 AND doc_id=$2 ORDER BY line_no",
                )
                .bind(cmd.org)
                .bind(id)
                .fetch_all(&mut *db)
                .await?;
                if ids.len() != i.lines.len() {
                    return Err(Error::State);
                }
                let lines = i
                    .lines
                    .iter()
                    .zip(ids)
                    .map(|(l, key)| shipment::Actual {
                        reservation_id: l.reservation_id,
                        line_id: Some(key),
                        actual_qty: l.base_qty.clone(),
                        unit_qty: l.unit_qty.clone(),
                        lot_id: l.lot_id,
                        serial_no: l.serial_no.clone(),
                    })
                    .collect();
                shipment::post_in(
                    db,
                    cmd,
                    id,
                    shipment::Post {
                        expected_version: 1,
                        lines,
                    },
                    parent,
                )
                .await?;
            }
            Corrected::SalesReturn(i) | Corrected::PurchaseReturn(i) => {
                let kind = if matches!(self.corrected, Corrected::SalesReturn(_)) {
                    returns::Kind::Sales
                } else {
                    returns::Kind::Purchase
                };
                returns::write_draft(db, cmd.org, member, kind, id, i).await?;
                returns::LockedDoc::load(db, cmd.org, id, kind)
                    .await?
                    .apply(db, cmd, member, parent)
                    .await?;
            }
        }
        sqlx::query("UPDATE rejected_trade_correction SET replacement_doc_id=$3 WHERE org_id=$1 AND doc_id=$2")
            .bind(cmd.org).bind(correction).bind(id).execute(db).await?;
        Ok(())
    }
}

pub(super) fn proposal(view: &Value) -> Result<Option<Replacement>> {
    view.get("replacement")
        .map(|p| serde_json::from_value(p.clone()).map_err(|_| Error::State))
        .transpose()
}
