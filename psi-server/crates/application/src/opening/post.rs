use super::{Head, Stored, validate::Prepared};
use crate::{
    command::{Error, Result},
    stock::lock_scope,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(super) struct Posted {
    pub doc: Uuid,
    pub posting: Uuid,
    pub rows: Vec<Value>,
}
pub(super) async fn apply(
    db: &mut PgConnection,
    org: Uuid,
    batch: Uuid,
    member: Uuid,
    head: &Head,
    rows: &[Stored],
    prepared: Vec<Prepared>,
) -> Result<Posted> {
    let already:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM opening_import WHERE org_id=$1 AND kind='stock' AND status='posted')")
        .bind(org).fetch_one(&mut *db).await?;
    if already {
        return Err(Error::State);
    }
    let reviewer = head.approved_by.ok_or(Error::State)?;
    let mut order = Vec::new();
    for (index, p) in prepared.iter().enumerate() {
        let key = p
            .line
            .identity
            .key(&p.master.tracking_mode, p.master.expiry_required)?;
        order.push((p.line.sku_id, key, p.line.identity.lot_id, index));
    }
    order.sort_unstable();
    let arrival: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *db)
        .await?;
    let mut identities = BTreeMap::new();
    for (sku, key, _, index) in order {
        let p = &prepared[index];
        let lot = p
            .line
            .identity
            .resolve(db, org, sku, &p.master.tracking_mode, key, arrival)
            .await?;
        // A receipt, recall or date verification may have acquired the lot since validation.
        let (recall, verified): (String, Option<DateTime<Utc>>) = sqlx::query_as(
            "SELECT recall_status,verified_at FROM lot WHERE org_id=$1 AND id=$2 FOR UPDATE",
        )
        .bind(org)
        .bind(lot)
        .fetch_one(&mut *db)
        .await?;
        let expected = &p.facts["lot"];
        if (!expected.is_null() && expected["id"] != json!(lot))
            || expected["verified_at"] != json!(verified)
            || expected["recall_status"].as_str().unwrap_or("clear") != recall
        {
            return Err(Error::State);
        }
        identities.insert(index, lot);
    }
    for (wh, sku) in prepared
        .iter()
        .map(|p| (p.line.warehouse_id, p.line.sku_id))
        .collect::<BTreeSet<_>>()
    {
        lock_scope(db, org, wh, sku).await?;
    }
    let time: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *db)
        .await?;
    let doc = Uuid::now_v7();
    let posting = Uuid::now_v7();
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by,approved_by,evidence_ref)
        VALUES($1,$2,$3,'opening','approved',$4,$5,$6,$7)").bind(org).bind(doc).bind(format!("OP-{doc}")).bind(head.business_date)
        .bind(head.requested_by).bind(reviewer).bind(&head.source_ref).execute(&mut *db).await?;
    sqlx::query("INSERT INTO posting(org_id,id,doc_id,posted_at,posted_by) VALUES($1,$2,$3,$4,$5)")
        .bind(org)
        .bind(posting)
        .bind(doc)
        .bind(time)
        .bind(member)
        .execute(&mut *db)
        .await?;
    let mut targets = Vec::new();
    for (index, (p, r)) in prepared.iter().zip(rows).enumerate() {
        let lot = identities[&index];
        let line = &p.line;
        let target = Uuid::now_v7();
        if p.master.tracking_mode == "serial" {
            let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM stock_balance WHERE org_id=$1 AND lot_id=$2 AND on_hand>0)")
                .bind(org).bind(lot).fetch_one(&mut *db).await?;
            if used {
                return Err(Error::SerialConflict);
            }
        }
        if line.quality == "qualified" && p.master.expiry_required {
            // The independent approver attests the dated source evidence in the approved import.
            sqlx::query("UPDATE lot SET verified_at=$3,verified_by=$4,date_rule_version=$5,date_source=$6,version=version+1
                WHERE org_id=$1 AND id=$2 AND verified_at IS NULL")
                .bind(org).bind(lot).bind(time).bind(reviewer).bind(line.date_rule_version).bind(&line.date_source).execute(&mut *db).await?;
            sqlx::query("UPDATE lot SET date_locked_at=$3,version=version+1 WHERE org_id=$1 AND id=$2 AND date_locked_at IS NULL")
                .bind(org).bind(lot).bind(time).execute(&mut *db).await?;
        }
        let bucket:Uuid=sqlx::query_scalar("INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality,on_hand,value)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::qty,$9) ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality) DO UPDATE
            SET on_hand=stock_balance.on_hand+excluded.on_hand,value=stock_balance.value+excluded.value
            WHERE stock_balance.value <= 9223372036854775807-excluded.value AND stock_balance.on_hand+excluded.on_hand < 100000000000000 RETURNING id")
            .bind(org).bind(Uuid::now_v7()).bind(line.warehouse_id).bind(line.sku_id).bind(lot).bind(&p.master.tracking_mode)
            .bind(&line.quality).bind(&line.base_qty).bind(p.value).fetch_optional(&mut *db).await?.ok_or(Error::State)?;
        sqlx::query("INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,base_qty,unit_code,unit_qty,base_per_unit,
            sku_description,opening_import_id,opening_row_id,opening_import_key,input_value_minor,tracking_mode,target_quality,quality_reason,reason,evidence_ref)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::qty,$9,$10::text::qty,$11::text::qty,$12,$13,$14,$15,$16,$17,$18,'opening',$19,$20)")
            .bind(org).bind(target).bind(doc).bind(r.row_no).bind(line.warehouse_id).bind(line.sku_id).bind(lot).bind(&line.base_qty)
            .bind(&line.unit_code).bind(&line.unit_qty).bind(&p.master.ratio).bind(&p.master.description).bind(batch).bind(r.id)
            .bind(format!("{batch}:{}",r.row_no)).bind(p.value).bind(&p.master.tracking_mode).bind(&line.quality).bind(&line.reason).bind(&line.evidence_ref).execute(&mut *db).await?;
        sqlx::query("INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
            VALUES($1,$2,$3,$4,$5,1,$6,$7,$8,$9,$10,$11::text::qty,$12,$13)").bind(org).bind(Uuid::now_v7()).bind(posting).bind(doc)
            .bind(target).bind(bucket).bind(line.warehouse_id).bind(&line.quality).bind(line.sku_id).bind(lot).bind(&line.base_qty).bind(p.value).bind(time).execute(&mut *db).await?;
        sqlx::query("INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality) VALUES($1,$2,$3,$4,$5,$6)
            ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date) DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at")
            .bind(org).bind(head.business_date).bind(line.warehouse_id).bind(line.sku_id).bind(lot).bind(&line.quality).execute(&mut *db).await?;
        sqlx::query("UPDATE opening_import_row SET status='posted',version=version+1,updated_at=now() WHERE org_id=$1 AND id=$2")
            .bind(org).bind(r.id).execute(&mut *db).await?;
        targets.push(json!({"row_no":r.row_no,"row_id":r.id,"target_id":target}));
    }
    sqlx::query("UPDATE stock_doc SET status='posted',version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(doc)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE posting SET sealed_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(posting)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE opening_import SET status='posted',posting_id=$3,stock_doc_id=$4,posted_at=$5,version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(org).bind(batch).bind(posting).bind(doc).bind(time).execute(db).await?;
    Ok(Posted {
        doc,
        posting,
        rows: targets,
    })
}
