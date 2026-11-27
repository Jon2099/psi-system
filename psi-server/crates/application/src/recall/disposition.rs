use crate::command::{Command, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Returned,
    Destroyed,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Disposition {
    pub shipment_line_id: Uuid,
    pub customer_id: Uuid,
    pub lot_id: Uuid,
    pub kind: Kind,
    pub quantity: String,
    pub return_line_id: Option<Uuid>,
    pub evidence_line_key: String,
    pub evidence_ref: String,
}

impl Disposition {
    fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Returned => "returned",
            Kind::Destroyed => "destroyed",
        }
    }

    async fn existing(&self, db: &mut PgConnection, org: Uuid) -> Result<Option<Uuid>> {
        let row:Option<(Uuid,bool)>=sqlx::query_as("SELECT id,shipment_line_id=$3 AND kind=$4 AND quantity=$5::text::qty
            AND return_line_id IS NOT DISTINCT FROM $6 AND evidence_ref=$7 FROM recall_disposition WHERE org_id=$1 AND evidence_line_key=$2")
            .bind(org).bind(&self.evidence_line_key).bind(self.shipment_line_id).bind(self.kind()).bind(&self.quantity)
            .bind(self.return_line_id).bind(&self.evidence_ref).fetch_optional(db).await?;
        match row {
            Some((id, true)) => Ok(Some(id)),
            Some((_, false)) => Err(Error::Conflict),
            None => Ok(None),
        }
    }

    async fn record(&self, db: &mut PgConnection, org: Uuid, member: Uuid) -> Result<Uuid> {
        if let Some(ret) = self.return_line_id {
            let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM effective_sales_return
                WHERE org_id=$1 AND doc_line_id=$2 AND original_line_id=$3 AND lot_id=$4 AND base_qty=$5::text::qty)")
                .bind(org).bind(ret).bind(self.shipment_line_id).bind(self.lot_id).bind(&self.quantity).fetch_one(&mut *db).await?;
            if !valid {
                return Err(Error::State);
            }
        }
        // Physical returns count once (from posted trade lines), including returns without a recall evidence record.
        let fits: bool = sqlx::query_scalar(
            "SELECT outstanding_qty >= CASE WHEN $3='destroyed' THEN $4::text::qty ELSE 0 END
            FROM recall_shipment_progress WHERE org_id=$1 AND id=$2",
        )
        .bind(org)
        .bind(self.shipment_line_id)
        .bind(self.kind())
        .bind(&self.quantity)
        .fetch_one(&mut *db)
        .await?;
        if !fits {
            return Err(Error::ReturnExceeded);
        }
        let id = Uuid::now_v7();
        let inserted=sqlx::query("INSERT INTO recall_disposition(org_id,id,shipment_line_id,kind,quantity,return_line_id,evidence_line_key,evidence_ref,recorded_by)
            VALUES($1,$2,$3,$4,$5::text::qty,$6,$7,$8,$9) ON CONFLICT DO NOTHING")
            .bind(org).bind(id).bind(self.shipment_line_id).bind(self.kind()).bind(&self.quantity).bind(self.return_line_id)
            .bind(&self.evidence_line_key).bind(&self.evidence_ref).bind(member).execute(&mut *db).await?;
        if inserted.rows_affected() == 1 {
            Ok(id)
        } else {
            self.existing(db, org).await?.ok_or(Error::Conflict)
        }
    }
}

pub async fn dispose(
    pool: &PgPool,
    cmd: Command<'_>,
    case: Uuid,
    input: Disposition,
) -> Result<Value> {
    if input.evidence_line_key.trim().is_empty()
        || input.evidence_ref.trim().is_empty()
        || matches!(input.kind, Kind::Returned) != input.return_line_id.is_some()
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "quality_supervisor").await?;
    let case_state:String=sqlx::query_scalar("SELECT c.status FROM recall_case c JOIN recall_lot l ON (l.org_id,l.case_id)=(c.org_id,c.id)
        WHERE c.org_id=$1 AND c.id=$2 AND l.lot_id=$3 FOR SHARE OF c,l").bind(cmd.org).bind(case).bind(input.lot_id)
        .fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    // Returns and dispositions both serialize on the original shipment line before measuring remaining exposure.
    let (wh,sku,scale):(Uuid,Uuid,i16)=sqlx::query_as("SELECT l.warehouse_id,l.sku_id,s.qty_scale FROM stock_doc_line l
        JOIN recall_exposure ex ON (ex.org_id,ex.shipment_line_id,ex.lot_id)=(l.org_id,l.id,l.lot_id) AND ex.case_id=$6
        JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id)
        JOIN trade_posting p ON (p.org_id,p.posting_id)=(t.org_id,t.posting_id)
        JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
        JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(l.org_id,l.warehouse_id) AND g.member_id=$4
        WHERE l.org_id=$1 AND l.id=$2 AND l.lot_id=$3 AND p.partner_id=$5 FOR UPDATE OF l FOR SHARE OF g")
        .bind(cmd.org).bind(input.shipment_line_id).bind(input.lot_id).bind(member).bind(input.customer_id).bind(case)
        .fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id=$2 FOR UPDATE")
        .bind(cmd.org)
        .bind(input.lot_id)
        .fetch_one(&mut *tx)
        .await?;
    if psi_domain::positive_or_zero(&input.quantity, scale as u32) != Ok(true) {
        return Err(Error::Invalid);
    }
    let hash =
        Sha256::digest(serde_json::to_vec(&(case, &input)).expect("disposition serialization"));
    if let Some(reply) = cmd
        .claim(&mut tx, member, "recall.disposition", case, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    let old = input.existing(&mut tx, cmd.org).await?;
    let id = if let Some(old) = old {
        old
    } else {
        if case_state != "active" {
            return Err(Error::State);
        }
        let eligible:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM reversal_source x WHERE x.org_id=$1 AND x.original_line_id=$2 AND x.effective_posting_id IS NOT NULL)
            AND NOT EXISTS(SELECT FROM trade_line t JOIN reversal_request r ON (r.org_id,r.original_posting_id)=(t.org_id,t.posting_id)
                WHERE t.org_id=$1 AND t.doc_line_id=$2 AND r.state IN ('acquiring','held','cancelling'))")
            .bind(cmd.org).bind(input.shipment_line_id).fetch_one(&mut *tx).await?;
        if !eligible {
            return Err(Error::State);
        }
        input.record(&mut tx, cmd.org, member).await?
    };
    if case_state == "draft" {
        return Err(Error::State);
    }
    if case_state == "active" {
        sqlx::query("INSERT INTO recall_contact(org_id,id,case_id,lot_id,sku_id,shipment_line_id,customer_id,disposition)
            VALUES($1,$2,$3,$4,$5,$6,$7,'pending') ON CONFLICT(org_id,case_id,shipment_line_id) DO NOTHING")
            .bind(cmd.org).bind(Uuid::now_v7()).bind(case).bind(input.lot_id).bind(sku).bind(input.shipment_line_id).bind(input.customer_id)
            .execute(&mut *tx).await?;
    }
    let reply = json!({"id":id,"shipment_line_id":input.shipment_line_id,"warehouse_id":wh,"kind":input.kind,"evidence_line_key":input.evidence_line_key});
    cmd.finish(&mut tx, member, "recall.disposition", case, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
