use chrono::{DateTime, NaiveDate, Utc};
use prost::Message;
use sqlx::{PgPool, types::Json};
use tonic::Status;
use uuid::Uuid;

include!(concat!(env!("OUT_DIR"), "/trade_scan.v1.rs"));

mod minor_units {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &i64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Copy, Clone)]
pub enum Window {
    BusinessDays,
    ReceiptTime,
}

impl Window {
    pub fn bounds(self, start: &str, end: &str) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let start = self.parse(start)?;
        let end = self.parse(end)?;
        (start < end).then_some((start, end))
    }
    fn parse(self, value: &str) -> Option<DateTime<Utc>> {
        match self {
            Self::BusinessDays => {
                let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
                Some(date.and_hms_opt(0, 0, 0)?.and_utc())
            }
            Self::ReceiptTime => {
                let time = DateTime::parse_from_rfc3339(value).ok()?.to_utc();
                time.timestamp_subsec_nanos()
                    .is_multiple_of(1000)
                    .then_some(time)
            }
        }
    }
}

fn unavailable(_: sqlx::Error) -> Status {
    Status::unavailable("TRADE_SCAN_UNAVAILABLE")
}

pub async fn expire(pool: &PgPool) -> sqlx::Result<bool> {
    let deleted = sqlx::query(
        "DELETE FROM trade_scan_snapshot WHERE id IN (
        SELECT id FROM trade_scan_snapshot WHERE expires_at<=now() ORDER BY expires_at
        LIMIT 16 FOR UPDATE SKIP LOCKED)",
    )
    .execute(pool)
    .await?;
    Ok(deleted.rows_affected() > 0)
}

// Both callers authenticate the peer and authorize this organization before entering here.
pub async fn list(
    pool: &PgPool,
    org: Uuid,
    input: ListPostingsRequest,
    window: Window,
    materialize: &'static str,
) -> Result<PostingPage, Status> {
    let (start, end) = window
        .bounds(&input.window_start, &input.window_end)
        .ok_or_else(|| Status::invalid_argument("INVALID_SCAN_WINDOW"))?;
    let limit = match input.page_size {
        0 => 50,
        n @ 1..=100 => n as i64,
        _ => return Err(Status::invalid_argument("INVALID_PAGE_SIZE")),
    };
    let fresh = input.watermark.is_empty();
    let snapshot = if fresh {
        Uuid::now_v7()
    } else {
        input
            .watermark
            .parse()
            .map_err(|_| Status::invalid_argument("INVALID_SCAN_WATERMARK"))?
    };
    let invalid_cursor = || Status::invalid_argument("INVALID_SCAN_CURSOR");
    let cursor: Option<Uuid> = if input.cursor.is_empty() {
        None
    } else {
        if fresh {
            return Err(invalid_cursor());
        }
        Some(input.cursor.parse().map_err(|_| invalid_cursor())?)
    };
    let mut tx = pool.begin().await.map_err(unavailable)?;
    if fresh {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        sqlx::query("INSERT INTO trade_scan_snapshot (id,org_id,window_start,window_end) VALUES ($1,$2,$3,$4)")
            .bind(snapshot).bind(org).bind(start).bind(end).execute(&mut *tx).await.map_err(unavailable)?;
        sqlx::query(materialize)
            .bind(snapshot)
            .bind(org)
            .bind(start)
            .bind(end)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
    }
    let (read_at, expires_at, source_watermark): (DateTime<Utc>, DateTime<Utc>, String) =
        sqlx::query_as("SELECT read_at,expires_at,source_watermark FROM trade_scan_snapshot
          WHERE id=$1 AND org_id=$2 AND window_start=$3 AND window_end=$4 AND expires_at>clock_timestamp() FOR SHARE")
        .bind(snapshot).bind(org).bind(start).bind(end).fetch_optional(&mut *tx).await.map_err(unavailable)?
        .ok_or_else(|| Status::failed_precondition("SCAN_WATERMARK_UNAVAILABLE"))?;
    let mut position: i64 = if let Some(cursor) = cursor {
        sqlx::query_scalar(
            "SELECT position FROM trade_scan_row WHERE snapshot_id=$1 AND cursor_id=$2",
        )
        .bind(snapshot)
        .bind(cursor)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?
        .ok_or_else(invalid_cursor)?
    } else {
        0
    };
    let mut response = PostingPage {
        watermark: snapshot.to_string(),
        source_watermark,
        read_at: read_at.to_rfc3339(),
        expires_at: expires_at.to_rfc3339(),
        ..Default::default()
    };
    // Fetch a small batch at a time. A single posting can contain 1000 detail lines.
    let mut last_cursor = None;
    let mut bytes = 0;
    'page: loop {
        let rows: Vec<(i64,Uuid,Json<Posting>)> = sqlx::query_as(
            "SELECT position,cursor_id,body FROM trade_scan_row WHERE snapshot_id=$1 AND position>$2 ORDER BY position LIMIT $3")
            .bind(snapshot).bind(position).bind((limit + 1 - response.postings.len() as i64).min(8))
            .fetch_all(&mut *tx).await.map_err(unavailable)?;
        if rows.is_empty() {
            break;
        }
        for (pos, row_cursor, Json(row)) in rows {
            let size = row.encoded_len() + 8;
            if response.postings.len() as i64 == limit || bytes + size > 3_900_000 {
                response.next_cursor = last_cursor
                    .ok_or_else(|| Status::resource_exhausted("SCAN_POSTING_TOO_LARGE"))?;
                break 'page;
            }
            position = pos;
            last_cursor = Some(row_cursor.to_string());
            bytes += size;
            response.postings.push(row);
        }
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(response)
}

pub async fn observe(
    pool: &PgPool,
    org: Uuid,
    posting: Uuid,
    version: i64,
    sql: &'static str,
) -> Result<PostingObservation, Status> {
    let (read_at, source_watermark, record): (DateTime<Utc>, String, Option<Json<Posting>>) =
        sqlx::query_as(sql)
            .bind(org)
            .bind(posting)
            .bind(version)
            .fetch_one(pool)
            .await
            .map_err(unavailable)?;
    Ok(PostingObservation {
        org_id: org.to_string(),
        posting_id: posting.to_string(),
        aggregate_version: version,
        read_at: read_at.to_rfc3339(),
        source_watermark,
        posting: record.map(|x| x.0),
    })
}
