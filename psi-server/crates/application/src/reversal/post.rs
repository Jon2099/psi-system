use super::{Command, Error, Original, Result};
use crate::trade::Trade;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Leg {
    line: Uuid,
    leg_no: i16,
    bucket_id: Uuid,
    qty: String,
    value: i64,
}

async fn lock_sources(db: &mut PgConnection, org: Uuid, h: &Original) -> Result<()> {
    for (table, key) in [
        ("purchase_order", "purchase_line_id"),
        ("sales_order", "sales_line_id"),
    ] {
        let sql=format!("SELECT o.id FROM {table} o WHERE o.org_id=$1 AND EXISTS(SELECT FROM {table}_line l
            JOIN trade_line t ON (t.org_id,t.{key})=(l.org_id,l.id) WHERE l.org_id=o.org_id AND l.order_id=o.id AND t.posting_id=$2)
            ORDER BY o.id FOR UPDATE");
        sqlx::query(&sql)
            .bind(org)
            .bind(h.id)
            .fetch_all(&mut *db)
            .await?;
        let sql=format!("SELECT l.id FROM {table}_line l WHERE l.org_id=$1 AND l.id IN (SELECT {key} FROM trade_line
            WHERE org_id=$1 AND posting_id=$2) ORDER BY l.id FOR UPDATE");
        sqlx::query(&sql)
            .bind(org)
            .bind(h.id)
            .fetch_all(&mut *db)
            .await?;
    }
    // Settlement, archiving and correction serialize on the same dispatch line.
    sqlx::query("SELECT dispatch_line_id FROM transfer_line WHERE org_id=$1 AND
        (dispatch_line_id=ANY($2) OR dispatch_line_id IN (SELECT dispatch_line_id FROM transfer_leg WHERE org_id=$1 AND doc_line_id=ANY($2)))
        ORDER BY dispatch_line_id FOR UPDATE").bind(org).bind(&h.lines).fetch_all(&mut *db).await?;
    sqlx::query("SELECT id FROM inspection WHERE org_id=$1 AND disposition_doc_id=$2 FOR UPDATE")
        .bind(org)
        .bind(h.doc_id)
        .fetch_optional(&mut *db)
        .await?;
    // Return processing also locks order headers before execution lines.
    sqlx::query("SELECT l.id FROM stock_doc_line l WHERE l.org_id=$1 AND (l.id=ANY($2)
        OR l.id IN (SELECT original_line_id FROM return_source WHERE org_id=$1 AND doc_line_id=ANY($2))
        OR l.id IN (SELECT source_stock_line_id FROM inspection WHERE org_id=$1 AND disposition_doc_id=$3))
        ORDER BY l.id FOR UPDATE").bind(org).bind(&h.lines).bind(h.doc_id).fetch_all(&mut *db).await?;
    if h.kind == "shipment" {
        sqlx::query("SELECT id FROM reservation WHERE org_id=$1 AND id IN (SELECT reservation_id FROM shipment_source
            WHERE org_id=$1 AND doc_line_id=ANY($2)) ORDER BY id FOR UPDATE").bind(org).bind(&h.lines).fetch_all(&mut *db).await?;
    }
    sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id IN (SELECT lot_id FROM stock_entry WHERE org_id=$1 AND posting_id=$2)
        ORDER BY id FOR UPDATE").bind(org).bind(h.id).fetch_all(&mut *db).await?;
    let scopes:Vec<(Uuid,Uuid)>=sqlx::query_as("SELECT DISTINCT warehouse_id,sku_id FROM stock_entry WHERE org_id=$1 AND posting_id=$2 ORDER BY 1,2")
        .bind(org).bind(h.id).fetch_all(&mut *db).await?;
    for (warehouse, sku) in scopes {
        crate::stock::lock_scope(db, org, warehouse, sku).await?;
    }
    sqlx::query("SELECT id FROM stock_balance WHERE org_id=$1 AND id IN (SELECT bucket_id FROM stock_entry WHERE org_id=$1 AND posting_id=$2)
        ORDER BY id FOR UPDATE").bind(org).bind(h.id).fetch_all(&mut *db).await?;
    Ok(())
}

async fn restore_transit(db: &mut PgConnection, org: Uuid, h: &Original) -> Result<()> {
    let routes: Vec<(Uuid,bool,bool)> = sqlx::query_as("SELECT w.id,w.enabled,t.dispatched=t.received+t.sent_back+t.lost
        AND NOT EXISTS (SELECT FROM stock_balance b WHERE b.org_id=w.org_id AND b.warehouse_id=w.id AND (b.on_hand<>0 OR b.value<>0 OR b.reserved<>0))
        FROM transfer_line t JOIN warehouse w ON (w.org_id,w.id)=(t.org_id,t.transit_warehouse_id)
        WHERE t.org_id=$1 AND w.system_managed AND w.kind='transit' AND t.dispatch_line_id IN
        (SELECT dispatch_line_id FROM transfer_leg WHERE org_id=$1 AND doc_line_id=ANY($2)) ORDER BY w.id FOR UPDATE OF w")
        .bind(org).bind(&h.lines).fetch_all(&mut *db).await?;
    for (id, enabled, empty_and_settled) in routes {
        if !enabled {
            if !empty_and_settled {
                return Err(Error::State);
            }
            sqlx::query(
                "UPDATE warehouse SET enabled=true,archived_at=NULL,archived_by=NULL WHERE org_id=$1 AND id=$2",
            )
            .bind(org)
            .bind(id)
            .execute(&mut *db)
            .await?;
        }
    }
    Ok(())
}

async fn reverse_stock(
    db: &mut PgConnection,
    org: Uuid,
    doc: Uuid,
    source: Uuid,
    posting: Uuid,
    time: DateTime<Utc>,
) -> Result<()> {
    let legs:Vec<Leg>=sqlx::query_as("SELECT s.doc_line_id AS line,e.leg_no,e.bucket_id,(-e.delta_qty)::text qty,-e.delta_value AS value
        FROM reversal_source s JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(s.org_id,s.original_line_id)
        WHERE s.org_id=$1 AND s.doc_id=$2 AND e.posting_id=$3 ORDER BY (e.delta_qty<0),e.bucket_id,e.id")
        .bind(org).bind(doc).bind(source).fetch_all(&mut *db).await?;
    if legs.is_empty() {
        return Err(Error::State);
    }
    for leg in legs {
        let changed=sqlx::query("UPDATE stock_balance b SET on_hand=on_hand+$3::text::qty,value=value+$4 WHERE org_id=$1 AND id=$2
            AND on_hand+$3::text::qty>=reserved AND value+$4>=0 AND (on_hand+$3::text::qty>0 OR value+$4=0)
            AND (tracking_mode<>'serial' OR ($3::text::qty<0 OR NOT EXISTS(
                SELECT FROM stock_balance other WHERE other.org_id=b.org_id AND other.lot_id=b.lot_id AND other.on_hand>0)))")
            .bind(org).bind(leg.bucket_id).bind(&leg.qty).bind(leg.value).execute(&mut *db).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Insufficient);
        }
        sqlx::query("INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
            SELECT org_id,$3,$4,$5,$6,$7,id,warehouse_id,quality,sku_id,lot_id,$8::text::qty,$9,$10 FROM stock_balance WHERE org_id=$1 AND id=$2")
            .bind(org).bind(leg.bucket_id).bind(Uuid::now_v7()).bind(posting).bind(doc).bind(leg.line).bind(leg.leg_no)
            .bind(&leg.qty).bind(leg.value).bind(time).execute(&mut *db).await?;
    }
    sqlx::query("INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality)
        SELECT DISTINCT e.org_id,d.business_date,e.warehouse_id,e.sku_id,e.lot_id,e.quality FROM stock_entry e JOIN stock_doc d ON (d.org_id,d.id)=(e.org_id,e.doc_id)
        WHERE e.org_id=$1 AND e.posting_id=$2 ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date)
        DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at").bind(org).bind(posting).execute(db).await?;
    Ok(())
}

async fn fulfillment(db: &mut PgConnection, org: Uuid, h: &Original) -> Result<()> {
    let (table, key, column) = match h.kind.as_str() {
        "receipt" => ("purchase_order", "purchase_line_id", "received"),
        "shipment" => ("sales_order", "sales_line_id", "shipped"),
        "sales_return" => ("sales_order", "sales_line_id", ""),
        "purchase_return" => ("purchase_order", "purchase_line_id", ""),
        _ => return Ok(()),
    };
    if !column.is_empty() {
        let totals = format!(
            "SELECT {key} AS id,sum(base_qty) qty FROM trade_line WHERE org_id=$1 AND posting_id=$2 GROUP BY {key}"
        );
        let reopen = if h.kind == "receipt" {
            "AND l.closed=0"
        } else {
            ""
        };
        let update=format!("WITH totals AS ({totals}), changed AS (UPDATE {table}_line l SET {column}=l.{column}-t.qty FROM totals t,{table} o
            WHERE l.org_id=$1 AND l.id=t.id AND (o.org_id,o.id)=(l.org_id,l.order_id)
            AND o.status='confirmed' {reopen} AND l.{column}>=t.qty RETURNING l.id)
            SELECT count(*)>0 AND count(*)=(SELECT count(*) FROM totals) FROM changed");
        if !sqlx::query_scalar::<_, bool>(&update)
            .bind(org)
            .bind(h.id)
            .fetch_one(&mut *db)
            .await?
        {
            return Err(Error::State);
        }
    }
    let update=format!("UPDATE {table} SET version=version+1 WHERE org_id=$1 AND id IN (SELECT l.order_id FROM {table}_line l
        JOIN trade_line t ON (t.org_id,t.{key})=(l.org_id,l.id) WHERE t.org_id=$1 AND t.posting_id=$2)");
    sqlx::query(&update)
        .bind(org)
        .bind(h.id)
        .execute(db)
        .await?;
    Ok(())
}

async fn reservations(
    db: &mut PgConnection,
    org: Uuid,
    source: Uuid,
    posting: Uuid,
    member: Uuid,
    time: DateTime<Utc>,
) -> Result<()> {
    let events: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT id,reservation_id,quantity::text FROM reservation_event
        WHERE org_id=$1 AND posting_id=$2 AND kind='ship' ORDER BY reservation_id,id",
    )
    .bind(org)
    .bind(source)
    .fetch_all(&mut *db)
    .await?;
    if events.is_empty() {
        return Err(Error::State);
    }
    for (event, r, qty) in events {
        let (restore, bucket): (bool, Uuid) = sqlx::query_as(include_str!("reservation.sql"))
            .bind(org)
            .bind(r)
            .bind(time)
            .fetch_one(&mut *db)
            .await?;
        let changed=sqlx::query("UPDATE reservation SET shipped=shipped-$3::text::qty,
            released=released+CASE WHEN $4 THEN 0 ELSE $3::text::qty END,
            state=CASE WHEN $4 THEN 'active' WHEN state='consumed' THEN 'released' ELSE state END,
            released_at=CASE WHEN NOT $4 AND state='consumed' THEN $6 ELSE released_at END,
            released_by=CASE WHEN NOT $4 AND state='consumed' THEN $5 ELSE released_by END,
            released_reason=CASE WHEN NOT $4 AND state='consumed' THEN 'reversal_release' ELSE released_reason END,version=version+1
            WHERE org_id=$1 AND id=$2 AND shipped>=$3::text::qty").bind(org).bind(r).bind(&qty).bind(restore).bind(member).bind(time).execute(&mut *db).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::State);
        }
        sqlx::query("INSERT INTO reservation_event(org_id,id,reservation_id,kind,quantity,reverses_id,posting_id,actor_ref,reason,occurred_at)
            VALUES($1,$2,$3,'reverse',$4::text::qty,$5,$6,$7,'shipment_reversal',$8)")
            .bind(org).bind(Uuid::now_v7()).bind(r).bind(&qty).bind(event).bind(posting).bind(member.to_string()).bind(time).execute(&mut *db).await?;
        if restore {
            sqlx::query("UPDATE stock_balance SET reserved=reserved+$3::text::qty WHERE org_id=$1 AND id=$2").bind(org).bind(bucket).bind(&qty).execute(&mut *db).await?;
        } else {
            sqlx::query("INSERT INTO reservation_event(org_id,id,reservation_id,kind,quantity,posting_id,actor_ref,reason,occurred_at)
                VALUES($1,$2,$3,'release',$4::text::qty,$5,$6,'reversal_release',$7)")
                .bind(org).bind(Uuid::now_v7()).bind(r).bind(&qty).bind(posting).bind(member.to_string()).bind(time).execute(&mut *db).await?;
        }
    }
    Ok(())
}

pub(super) async fn apply(
    db: &mut PgConnection,
    cmd: &Command<'_>,
    member: Uuid,
    doc: Uuid,
    h: &Original,
    hold: Option<Uuid>,
) -> Result<()> {
    let org = cmd.org;
    lock_sources(db, org, h).await?;
    let original:Vec<Uuid>=sqlx::query_scalar("SELECT original_line_id FROM reversal_source WHERE org_id=$1 AND doc_id=$2 ORDER BY original_line_id FOR UPDATE")
        .bind(org).bind(doc).fetch_all(&mut *db).await?;
    if original != h.lines {
        return Err(Error::State);
    }
    super::check_dependencies(db, org, member, h).await?;
    let time = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *db)
        .await?;
    let trade = match (h.partner_id, h.due_on, hold) {
        (Some(partner), Some(due), Some(id)) => Some(Trade::reversal(doc, partner, due, time, id)),
        (None, None, None) => None,
        (Some(_), Some(_), None) if h.finance_status.as_deref() == Some("needs_review") => None,
        _ => return Err(Error::State),
    };
    let posting = if let Some(t) = &trade {
        t.start(db, org, member).await?;
        t.id
    } else {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO posting(org_id,id,doc_id,posted_by,posted_at) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(org)
        .bind(id)
        .bind(doc)
        .bind(member)
        .bind(time)
        .execute(&mut *db)
        .await?;
        id
    };
    restore_transit(db, org, h).await?;
    reverse_stock(db, org, doc, h.id, posting, time).await?;
    fulfillment(db, org, h).await?;
    if h.kind == "shipment" {
        reservations(db, org, h.id, posting, member, time).await?;
    }
    sqlx::query("UPDATE reversal_source SET effective_posting_id=$3 WHERE org_id=$1 AND doc_id=$2")
        .bind(org)
        .bind(doc)
        .bind(posting)
        .execute(&mut *db)
        .await?;
    sqlx::query(include_str!("transfer.sql"))
        .bind(org)
        .bind(&h.lines)
        .execute(&mut *db)
        .await?;
    if h.kind == "transfer_dispatch" {
        sqlx::query("UPDATE transfer_line SET version=version+1 WHERE org_id=$1 AND dispatch_line_id=ANY($2)")
            .bind(org).bind(&h.lines).execute(&mut *db).await?;
    }
    if let Some(t) = trade {
        let lines: Vec<Value> = sqlx::query_scalar(include_str!("trade_lines.sql"))
            .bind(org)
            .bind(doc)
            .bind(posting)
            .fetch_all(&mut *db)
            .await?;
        if lines.len() != original.len() {
            return Err(Error::State);
        }
        t.seal(db, cmd, lines).await?;
        sqlx::query("UPDATE reversal_request SET state='posted' WHERE org_id=$1 AND doc_id=$2 AND state='held'").bind(org).bind(doc).execute(db).await?;
    } else {
        if h.kind == "opening" {
            let batch=sqlx::query("UPDATE opening_import i SET status='reversed',reversed_at=$4,reversal_ref=$3,version=i.version+1
                FROM stock_doc d WHERE i.org_id=$1 AND i.posting_id=$2 AND i.status='posted' AND d.org_id=$1 AND d.id=$5 AND d.opening_source_version=i.version")
                .bind(org).bind(h.id).bind(posting).bind(time).bind(doc).execute(&mut *db).await?;
            if batch.rows_affected() != 1 {
                return Err(Error::Version);
            }
        }
        if h.kind == "quality_change" {
            sqlx::query("UPDATE inspection SET status='reversed',version=version+1 WHERE org_id=$1 AND disposition_doc_id=$2 AND status='posted'")
                .bind(org).bind(h.doc_id).execute(&mut *db).await?;
        }
        sqlx::query(
            "UPDATE stock_doc SET status='posted',version=version+1 WHERE org_id=$1 AND id=$2",
        )
        .bind(org)
        .bind(doc)
        .execute(&mut *db)
        .await?;
        sqlx::query("UPDATE posting SET sealed_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(posting)
            .execute(db)
            .await?;
    }
    Ok(())
}
