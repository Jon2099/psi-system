use super::{Inspection, Source};
use crate::command::{Error, Result};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn apply(
    db: &mut PgConnection,
    org: Uuid,
    id: Uuid,
    member: Uuid,
    s: &Source,
    i: &Inspection,
    lock_dates: bool,
) -> Result<Value> {
    crate::stock::lock_scope(db, org, s.warehouse_id, s.sku_id).await?;
    let permitted:bool=sqlx::query_scalar("SELECT i.qualified_qty+i.quarantined_qty
        <=remaining_pending_qty(i.org_id,i.source_stock_line_id)
        AND NOT EXISTS(SELECT FROM reversal_source r WHERE r.org_id=i.org_id AND r.original_line_id=i.source_stock_line_id
            AND r.effective_posting_id IS NOT NULL)
        FROM inspection i WHERE i.org_id=$1 AND i.id=$2").bind(org).bind(id).fetch_one(&mut *db).await?;
    if !permitted {
        return Err(Error::InspectionQtyExceeded);
    }
    let doc = Uuid::now_v7();
    let posting = Uuid::now_v7();
    let time: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *db)
        .await?;
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by,evidence_ref)
        SELECT $1,$2,$3,'quality_change','draft',($4::timestamptz AT TIME ZONE w.timezone)::date,$5,i.evidence_ref
        FROM warehouse w JOIN inspection i ON i.org_id=w.org_id WHERE w.org_id=$1 AND w.id=$6 AND i.id=$7")
        .bind(org).bind(doc).bind(format!("QC-{doc}")).bind(time).bind(member).bind(s.warehouse_id).bind(id).execute(&mut *db).await?;
    sqlx::query("INSERT INTO posting(org_id,id,doc_id,posted_at,posted_by) VALUES($1,$2,$3,$4,$5)")
        .bind(org)
        .bind(posting)
        .bind(doc)
        .bind(time)
        .bind(member)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE inspection SET disposition_doc_id=$3,status='posted',version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(org).bind(id).bind(doc).execute(&mut *db).await?;
    if lock_dates {
        sqlx::query("UPDATE lot SET date_locked_at=$3,version=version+1 WHERE org_id=$1 AND id=$2 AND date_locked_at IS NULL")
            .bind(org).bind(s.lot_id).bind(time).execute(&mut *db).await?;
    }
    let (initial_qty, initial_value):(String,i64)=sqlx::query_as("SELECT on_hand::text,value FROM stock_balance
        WHERE org_id=$1 AND warehouse_id=$2 AND sku_id=$3 AND lot_id=$4 AND quality='pending' AND on_hand>0 FOR UPDATE")
        .bind(org).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).fetch_optional(&mut *db).await?.ok_or(Error::InspectionQtyExceeded)?;
    let portions:Vec<(String,String)>=sqlx::query_as("SELECT outcome,qty::text FROM inspection i
        CROSS JOIN LATERAL (VALUES ('qualified',qualified_qty),('quarantined',quarantined_qty)) p(outcome,qty)
        WHERE i.org_id=$1 AND i.id=$2 AND qty>0 ORDER BY outcome").bind(org).bind(id).fetch_all(&mut *db).await?;
    let mut lines = Vec::new();
    for (outcome, qty) in portions {
        let line = Uuid::now_v7();
        let moved: Option<Uuid> = sqlx::query_scalar(include_str!("move.sql"))
            .bind(org)
            .bind(id)
            .bind(doc)
            .bind(posting)
            .bind(line)
            .bind(&outcome)
            .bind(&qty)
            .bind(time)
            .bind(lines.len() as i32 + 1)
            .bind(Uuid::now_v7())
            .bind(Uuid::now_v7())
            .bind(Uuid::now_v7())
            .bind(&initial_qty)
            .bind(initial_value)
            .fetch_optional(&mut *db)
            .await?;
        if moved.is_none() {
            return Err(Error::InspectionQtyExceeded);
        }
        lines.push(json!({"doc_line_id":line,"outcome":outcome,"base_qty":qty}));
    }
    sqlx::query("UPDATE stock_doc SET status='posted',version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(doc)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE posting SET sealed_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(posting)
        .execute(db)
        .await?;
    Ok(
        json!({"id":id,"version":i.version+1,"status":"posted","disposition_doc_id":doc,"posting_id":posting,"lines":lines}),
    )
}
