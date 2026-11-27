mod compare;
use crate::psi::trade_reconciliation_service_client::TradeReconciliationServiceClient as Source;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use compare::{Finding, compare};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::BTreeMap;
use tonic::transport::Channel;
use trade_scan::{ListPostingsRequest, Posting, PostingLookup, PostingPage, Window};
use uuid::Uuid;

fn stamp(page: &PostingPage, q: &ListPostingsRequest) -> Value {
    json!({"snapshot_id":page.watermark,"source_watermark":page.source_watermark,"read_at":page.read_at,
        "window_start":q.window_start,"window_end":q.window_end})
}

async fn record(
    db: &PgPool,
    org: Uuid,
    reason: &str,
    psi: Option<&Posting>,
    finance: Option<&Posting>,
    stamps: Value,
) -> Result<()> {
    let row = psi.or(finance).context("empty observation pair")?;
    let posting = row.posting_id.parse::<Uuid>()?;
    let version = row.aggregate_version;
    let reference = format!(
        "{posting}/{}",
        version
            .map(|v| v.to_string())
            .unwrap_or_else(|| "unassigned".into())
    );
    let facts = json!({"psi":psi,"finance":finance});
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&facts)?));
    let evidence = json!({"observations":stamps,"facts":facts});
    let date = psi
        .and_then(|p| p.business_date.as_deref())
        .and_then(|s| s.parse::<NaiveDate>().ok())
        .or_else(|| {
            finance
                .and_then(|f| {
                    f.received_at
                        .as_ref()
                        .or(f.receipt_at.as_ref())
                        .or_else(|| f.lines.first().and_then(|l| l.booked_at.as_ref()))
                })
                .and_then(|d| d.parse::<DateTime<Utc>>().ok())
                .map(|t| t.date_naive())
        })
        .context("trade difference has no source date")?;
    let id = Uuid::now_v7();
    let mut tx = db.begin().await?;
    let inserted = sqlx::query(
        "INSERT INTO reconciliation_difference(org_id,id,statement_date,source,reference,
        channel_ref,currency,reason_code,reason,expected_minor,actual_minor,evidence_ref)
        VALUES ($1,$2,$3,'psi_trade_scan',$4,$5,'CNY',$6,$6,$7,$8,$9) ON CONFLICT DO NOTHING",
    )
    .bind(org)
    .bind(id)
    .bind(date)
    .bind(reference)
    .bind(fingerprint)
    .bind(reason)
    .bind(psi.and_then(|p| p.total_minor.parse::<i64>().ok()))
    .bind(finance.and_then(|p| p.total_minor.parse::<i64>().ok()))
    .bind(format!("trade-scan/{id}"))
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() > 0 {
        sqlx::query("INSERT INTO trade_scan_difference_evidence(org_id,difference_id,posting_id,aggregate_version,evidence)
            VALUES ($1,$2,$3,$4,$5)").bind(org).bind(id).bind(posting).bind(version).bind(evidence).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn run(
    db: &PgPool,
    channel: Channel,
    org: Uuid,
    business: (String, String),
    financial: (String, String),
) -> Result<Value> {
    Window::BusinessDays
        .bounds(&business.0, &business.1)
        .context("invalid business date window")?;
    Window::ReceiptTime
        .bounds(&financial.0, &financial.1)
        .context("invalid finance timestamp window")?;
    let mut source = Source::new(channel);
    let mut report = json!({});
    for (side, range) in [("psi", business), ("finance", financial)] {
        let forward = side == "psi";
        let mut q = ListPostingsRequest {
            org_id: org.to_string(),
            window_start: range.0,
            window_end: range.1,
            page_size: 50,
            ..Default::default()
        };
        let mut counts = BTreeMap::new();
        let mut summary = None;
        loop {
            let page = if forward {
                source.list_postings(q.clone()).await?.into_inner()
            } else {
                trade_scan::list(
                    db,
                    org,
                    q.clone(),
                    Window::ReceiptTime,
                    include_str!("../events/postings.sql"),
                )
                .await?
            };
            let origin = stamp(&page, &q);
            if let Some(initial) = &summary {
                ensure!(*initial == origin, "source changed scan watermark");
            } else {
                summary = Some(origin.clone());
            }
            ensure!(
                !page.watermark.is_empty()
                    && !page.source_watermark.is_empty()
                    && page.read_at.parse::<DateTime<Utc>>().is_ok(),
                "invalid scan metadata"
            );
            for item in &page.postings {
                ensure!(item.org_id == q.org_id, "organization mismatch");
                let posting = item.posting_id.parse()?;
                let (peer, peer_stamp) = if let Some(version) = item.aggregate_version {
                    ensure!(version > 0, "invalid trade generation");
                    let observation = if forward {
                        trade_scan::observe(db,org,posting,version,
                            "SELECT statement_timestamp(),pg_current_snapshot()::text,finance_trade_observation($1,$2,$3)").await?
                    } else {
                        source
                            .get_posting(PostingLookup {
                                org_id: q.org_id.clone(),
                                posting_id: item.posting_id.clone(),
                                aggregate_version: version,
                            })
                            .await?
                            .into_inner()
                    };
                    ensure!(
                        observation.org_id == q.org_id
                            && observation.posting_id == item.posting_id
                            && observation.aggregate_version == version
                            && !observation.source_watermark.is_empty()
                            && observation.read_at.parse::<DateTime<Utc>>().is_ok(),
                        "invalid point observation"
                    );
                    if let Some(p) = &observation.posting {
                        ensure!(
                            p.org_id == item.org_id
                                && p.posting_id == item.posting_id
                                && p.aggregate_version == Some(version),
                            "posting scope mismatch"
                        );
                    }
                    (
                        observation.posting,
                        json!({"source_watermark":observation.source_watermark,"read_at":observation.read_at}),
                    )
                } else {
                    ensure!(
                        !forward && item.status == "orphan_entries",
                        "missing trade generation"
                    );
                    (None, Value::Null)
                };
                let (psi, finance, stamps) = if forward {
                    (
                        Some(item),
                        peer.as_ref(),
                        json!({"psi":origin,"finance":peer_stamp}),
                    )
                } else {
                    (
                        peer.as_ref(),
                        Some(item),
                        json!({"psi":peer_stamp,"finance":origin}),
                    )
                };
                let key = match compare(psi, finance) {
                    Finding::Matched => "matched",
                    Finding::Pending => "pending",
                    Finding::Difference(reason) => {
                        record(db, org, reason, psi, finance, stamps).await?;
                        reason
                    }
                };
                *counts.entry(key).or_insert(0u64) += 1;
            }
            if page.next_cursor.is_empty() {
                break;
            }
            ensure!(
                page.next_cursor != q.cursor && !page.postings.is_empty(),
                "invalid continuation"
            );
            q.watermark = page.watermark;
            q.cursor = page.next_cursor;
        }
        report[side] = json!({"scan":summary,"counts":counts});
    }
    Ok(report)
}
