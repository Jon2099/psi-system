mod pgoutput;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use pgoutput::{Change, Commit, Decoder, Lsn};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, PgPool};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

const LOCK: i64 = 3_739_828_633_724_346_269;
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const PUBLICATIONS: &str = "finance_history_inserts,finance_history_settlements";

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct Source {
    system_id: String,
    database_oid: sqlx::postgres::types::Oid,
    timeline: i32,
}

async fn source(conn: &mut PgConnection) -> Result<Source> {
    let standby: bool = sqlx::query_scalar("SELECT pg_is_in_recovery()")
        .fetch_one(&mut *conn)
        .await?;
    ensure!(!standby, "finance history requires the current primary");
    Ok(sqlx::query_as(
        "SELECT system_identifier::text AS system_id,
            (SELECT oid FROM pg_database WHERE datname=current_database()) AS database_oid,
            ('x'||left(pg_walfile_name(pg_current_wal_insert_lsn()),8))::bit(32)::integer AS timeline
         FROM pg_control_system()",
    )
    .fetch_one(conn)
    .await?)
}

async fn slot_position(conn: &mut PgConnection, slot: &str) -> Result<Lsn> {
    let confirmed: Option<String> = sqlx::query_scalar(
        "SELECT confirmed_flush_lsn::text FROM pg_replication_slots
          WHERE slot_name=$1::text::name AND database=current_database()
            AND plugin='pgoutput' AND NOT temporary AND wal_status IN ('reserved','extended')",
    )
    .bind(slot)
    .fetch_optional(conn)
    .await?
    .flatten();
    confirmed
        .context("finance history slot is missing or has lost retained WAL")?
        .parse()
}

pub async fn bootstrap(
    db: &PgPool,
    slot: &str,
    snapshot: &str,
    expected_lsn: &str,
    expected_timeline: i32,
) -> Result<Value> {
    ensure!(
        !slot.is_empty()
            && slot.len() <= 63
            && slot
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'),
        "invalid history slot name"
    );
    ensure!(
        !snapshot.is_empty()
            && snapshot.len() <= 80
            && snapshot.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'),
        "invalid exported snapshot name"
    );
    let baseline: Lsn = expected_lsn.parse()?;
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    sqlx::query(&format!("SET TRANSACTION SNAPSHOT '{snapshot}'"))
        .execute(&mut *tx)
        .await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(LOCK)
        .fetch_one(&mut *tx)
        .await?;
    ensure!(locked, "finance history consumer is active");
    let source = source(&mut tx).await?;
    ensure!(
        source.timeline == expected_timeline,
        "finance history source timeline changed"
    );
    ensure!(
        slot_position(&mut tx, slot).await? == baseline,
        "finance history slot is not at the exported baseline"
    );

    let stream = Uuid::now_v7();
    let covered_from: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("UPDATE finance_history_stream SET retired_at=$1 WHERE retired_at IS NULL")
        .bind(covered_from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO finance_history_stream(id,system_id,database_oid,timeline,slot_name,covered_from,baseline_lsn,applied_lsn)
         VALUES ($1,$2,$3,$4,$5::text::name,$6,$7::text::pg_lsn,$7::text::pg_lsn)",
    ).bind(stream).bind(&source.system_id).bind(source.database_oid).bind(source.timeline).bind(slot)
        .bind(covered_from).bind(baseline.to_string()).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO finance_history_progress(stream_id,timeline,org_id,covered_from,applied_lsn)
         SELECT $1,$2,org_id,$3,$4::text::pg_lsn
         FROM (SELECT org_id FROM clearing_item UNION SELECT org_id FROM finance_member) organizations",
    ).bind(stream).bind(source.timeline).bind(covered_from).bind(baseline.to_string())
        .execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO finance_history_entry(org_id,stream_id,timeline,entry_kind,entry_id,committed_at,end_lsn,is_baseline)
         SELECT org_id,$1,$2,kind,id,$3,$4::text::pg_lsn,true
         FROM (SELECT org_id,id,'item' AS kind FROM clearing_item
               UNION ALL SELECT org_id,id,'allocation' FROM allocation) entries",
    ).bind(stream).bind(source.timeline).bind(covered_from).bind(baseline.to_string())
        .execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO finance_history_settlement(org_id,stream_id,timeline,settlement_id,end_lsn,committed_at,status,is_baseline)
         SELECT org_id,$1,$2,id,$4::text::pg_lsn,$3,status,true FROM settlement",
    ).bind(stream).bind(source.timeline).bind(covered_from).bind(baseline.to_string())
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(
        json!({"stream_id":stream,"timeline":source.timeline,"covered_from":covered_from,"baseline_lsn":baseline.to_string()}),
    )
}

#[derive(sqlx::FromRow)]
struct Stream {
    id: Uuid,
    #[sqlx(flatten)]
    source: Source,
    slot: String,
    applied: String,
    covered_from: DateTime<Utc>,
    heartbeat_at: Option<DateTime<Utc>>,
}

async fn heartbeat(conn: &mut PgConnection) -> Result<()> {
    let mut tx = conn.begin().await?;
    // A source transaction touching these tables must commit before this barrier
    // or acquire its write lock afterwards.
    if let Err(error) = sqlx::query(
        "LOCK TABLE clearing_item, open_item, allocation, settlement IN SHARE MODE NOWAIT",
    )
    .execute(&mut *tx)
    .await
    {
        if error
            .as_database_error()
            .is_some_and(|error| error.code().as_deref() == Some("55P03"))
        {
            tx.rollback().await?;
            return Ok(());
        }
        return Err(error.into());
    }
    sqlx::query("INSERT INTO finance_history_heartbeat VALUES ($1)")
        .bind(Uuid::now_v7())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn acknowledge(conn: &mut PgConnection, slot: &str, position: Lsn) -> Result<()> {
    let confirmed: String = sqlx::query_scalar(
        "SELECT end_lsn::text FROM pg_replication_slot_advance($1::text::name,$2::text::pg_lsn)",
    )
    .bind(slot)
    .bind(position.to_string())
    .fetch_one(conn)
    .await?;
    ensure!(
        confirmed.parse::<Lsn>()? == position,
        "finance history acknowledgement stopped before the durable position"
    );
    Ok(())
}

async fn step(conn: &mut PgConnection) -> Result<Value> {
    let stream: Stream = sqlx::query_as(
        "SELECT id,system_id,database_oid,timeline,slot_name::text AS slot,applied_lsn::text AS applied,
            covered_from,heartbeat_at
         FROM finance_history_stream WHERE retired_at IS NULL",
    ).fetch_optional(&mut *conn).await?.context("finance history has no initialized stream")?;
    ensure!(
        source(conn).await? == stream.source,
        "finance history source changed; initialize a baseline for the current timeline"
    );
    let mut applied: Lsn = stream.applied.parse()?;
    let confirmed = slot_position(conn, &stream.slot).await?;
    ensure!(
        confirmed <= applied,
        "finance history slot is ahead of the durable projection"
    );
    if confirmed < applied {
        acknowledge(conn, &stream.slot, applied).await?;
    }
    heartbeat(conn).await?;

    let rows: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT data FROM pg_logical_slot_peek_binary_changes(
             $1::text::name,NULL,1000,'proto_version','1','publication_names',$2)
             WITH ORDINALITY ORDER BY ordinality",
    )
    .bind(&stream.slot)
    .bind(PUBLICATIONS)
    .fetch_all(&mut *conn)
    .await?;
    let mut decoder = Decoder::default();
    let mut commits = Vec::new();
    for row in rows {
        if let Some(commit) = decoder.read(&row)? {
            commits.push(commit);
        }
    }
    decoder.finish()?;

    let mut trusted = stream.heartbeat_at;
    if !commits.is_empty() {
        let mut tx = conn.begin().await?;
        for commit in &commits {
            ensure!(
                commit.end > applied,
                "finance history WAL position did not advance"
            );
            ensure!(
                trusted.is_none_or(|covered| commit.at >= covered),
                "finance commit time regressed behind the last heartbeat"
            );
            let has_heartbeat = project(&mut tx, &stream, commit).await?;
            if has_heartbeat {
                trusted = Some(commit.at);
            }
            applied = commit.end;
        }
        sqlx::query(
            "UPDATE finance_history_progress SET applied_lsn=$2::text::pg_lsn,heartbeat_at=$3
             WHERE stream_id=$1 AND failed_lsn IS NULL",
        )
        .bind(stream.id)
        .bind(applied.to_string())
        .bind(trusted)
        .execute(&mut *tx)
        .await?;
        let last_barrier = commits
            .iter()
            .rev()
            .find(|commit| {
                commit
                    .changes
                    .iter()
                    .any(|change| matches!(change, Change::Heartbeat(_)))
            })
            .map(|commit| commit.end.to_string());
        sqlx::query(
            "UPDATE finance_history_stream SET applied_lsn=$2::text::pg_lsn,heartbeat_at=$3,
                heartbeat_lsn=coalesce($4::text::pg_lsn,heartbeat_lsn) WHERE id=$1",
        )
        .bind(stream.id)
        .bind(applied.to_string())
        .bind(trusted)
        .bind(last_barrier)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        acknowledge(conn, &stream.slot, applied).await?;
    }
    Ok(
        json!({"stream_id":stream.id,"timeline":stream.source.timeline,"applied_lsn":applied.to_string(),
        "heartbeat_at":trusted,"transactions":commits.len()}),
    )
}

#[derive(Default)]
struct TenantChanges<'a> {
    entries: Vec<(&'static str, Uuid)>,
    settlements: BTreeMap<Uuid, &'a str>,
}

async fn project(conn: &mut PgConnection, stream: &Stream, commit: &Commit) -> Result<bool> {
    let lsn = commit.end.to_string();
    let mut tenants: BTreeMap<Uuid, TenantChanges<'_>> = BTreeMap::new();
    let mut heartbeats = Vec::new();
    for change in &commit.changes {
        match change {
            Change::Item { org, id } => {
                tenants.entry(*org).or_default().entries.push(("item", *id))
            }
            Change::Allocation { org, id } => tenants
                .entry(*org)
                .or_default()
                .entries
                .push(("allocation", *id)),
            Change::Settlement { org, id, status } => {
                tenants
                    .entry(*org)
                    .or_default()
                    .settlements
                    .insert(*id, status);
            }
            Change::Heartbeat(id) => heartbeats.push(*id),
        }
    }
    for (org, changes) in tenants {
        sqlx::query(
            "INSERT INTO finance_history_progress(stream_id,timeline,org_id,covered_from,applied_lsn)
             VALUES ($1,$2,$3,$4,$5::text::pg_lsn) ON CONFLICT DO NOTHING",
        ).bind(stream.id).bind(stream.source.timeline).bind(org).bind(stream.covered_from)
            .bind(&stream.applied).execute(&mut *conn).await?;
        let active: bool = sqlx::query_scalar(
            "SELECT failed_lsn IS NULL FROM finance_history_progress
             WHERE (stream_id,timeline,org_id)=($1,$2,$3)",
        )
        .bind(stream.id)
        .bind(stream.source.timeline)
        .bind(org)
        .fetch_one(&mut *conn)
        .await?;
        if !active {
            continue;
        }

        let mut tenant = conn.begin().await?;
        match store_tenant(&mut tenant, stream, org, commit.at, &lsn, &changes).await {
            Ok(()) => tenant.commit().await?,
            Err(error)
                if error.as_database_error().is_some_and(|error| {
                    error.code().is_some_and(|code| code.starts_with("23"))
                }) =>
            {
                tenant.rollback().await?;
                sqlx::query(
                    "UPDATE finance_history_progress SET failed_lsn=$4::text::pg_lsn
                     WHERE (stream_id,timeline,org_id)=($1,$2,$3)",
                )
                .bind(stream.id)
                .bind(stream.source.timeline)
                .bind(org)
                .bind(&lsn)
                .execute(&mut *conn)
                .await?;
                tracing::error!(org_id=%org, stream_id=%stream.id, position=%lsn,
                    "finance history stopped for one organization after inconsistent source data");
            }
            Err(error) => return Err(error.into()),
        }
    }
    if !heartbeats.is_empty() {
        sqlx::query("DELETE FROM finance_history_heartbeat WHERE id=ANY($1)")
            .bind(&heartbeats)
            .execute(&mut *conn)
            .await?;
    }
    Ok(!heartbeats.is_empty())
}

async fn store_tenant(
    conn: &mut PgConnection,
    stream: &Stream,
    org: Uuid,
    at: DateTime<Utc>,
    lsn: &str,
    changes: &TenantChanges<'_>,
) -> sqlx::Result<()> {
    if !changes.entries.is_empty() {
        let kinds: Vec<_> = changes.entries.iter().map(|item| item.0).collect();
        let ids: Vec<_> = changes.entries.iter().map(|item| item.1).collect();
        sqlx::query(
            "INSERT INTO finance_history_entry(org_id,stream_id,timeline,entry_kind,entry_id,committed_at,end_lsn)
             SELECT $1,$2,$3,kind,id,$4,$5::text::pg_lsn FROM unnest($6::text[],$7::uuid[]) AS rows(kind,id)",
        ).bind(org).bind(stream.id).bind(stream.source.timeline).bind(at).bind(lsn)
            .bind(&kinds).bind(&ids).execute(&mut *conn).await?;
    }
    if !changes.settlements.is_empty() {
        let ids: Vec<_> = changes.settlements.keys().copied().collect();
        let statuses: Vec<_> = changes.settlements.values().copied().collect();
        sqlx::query(
            "INSERT INTO finance_history_settlement(org_id,stream_id,timeline,settlement_id,end_lsn,committed_at,status)
             SELECT $1,$2,$3,id,$5::text::pg_lsn,$4,status FROM unnest($6::uuid[],$7::text[]) AS rows(id,status)",
        ).bind(org).bind(stream.id).bind(stream.source.timeline).bind(at).bind(lsn)
            .bind(&ids).bind(&statuses).execute(&mut *conn).await?;
    }
    Ok(())
}

pub async fn consume(url: &str, once: bool) -> Result<()> {
    let mut conn = PgConnection::connect(url).await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(LOCK)
        .fetch_one(&mut conn)
        .await?;
    ensure!(locked, "finance history consumer is already active");
    let mut interval = tokio::time::interval(POLL_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let progress = step(&mut conn).await?;
        if once {
            println!("{progress}");
            return Ok(());
        }
        tracing::debug!(progress=%progress, "finance history advanced");
    }
}

/// Sign only cutoffs reached by a decoded source write barrier.
pub(crate) async fn issue(
    conn: &mut PgConnection,
    org: Uuid,
    cutoff: DateTime<Utc>,
) -> crate::error::Result<()> {
    use crate::error::Error;

    let initialized: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM finance_history_stream WHERE retired_at IS NULL AND covered_from<$1)",
    ).bind(cutoff).fetch_one(&mut *conn).await?;
    if !initialized {
        return Err(Error::invalid("HISTORY_NOT_COVERED"));
    }
    let watermark: Option<(
        Uuid,
        i32,
        DateTime<Utc>,
        String,
        Option<DateTime<Utc>>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT id,timeline,covered_from,applied_lsn::text,heartbeat_at,heartbeat_lsn::text
             FROM finance_history_live_source() WHERE covered_from<$1",
    )
    .bind(cutoff)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((stream, timeline, covered_from, applied, heartbeat, through)) = watermark else {
        return Err(Error::invalid("HISTORY_NOT_COVERED"));
    };
    let paused: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM finance_history_progress
            WHERE (stream_id,timeline,org_id)=($1,$2,$3) AND failed_lsn IS NOT NULL)",
    )
    .bind(stream)
    .bind(timeline)
    .bind(org)
    .fetch_one(&mut *conn)
    .await?;
    if paused {
        return Err(Error::invalid("HISTORY_NOT_COVERED"));
    }
    let Some(through) = through.filter(|_| heartbeat.is_some_and(|at| at > cutoff)) else {
        return Err(Error::unavailable("HISTORY_PROJECTION_PENDING"));
    };
    sqlx::query(
        "INSERT INTO finance_history_progress(stream_id,timeline,org_id,covered_from,applied_lsn,heartbeat_at)
         VALUES ($1,$2,$3,$4,$5::text::pg_lsn,$6) ON CONFLICT DO NOTHING",
    ).bind(stream).bind(timeline).bind(org).bind(covered_from).bind(applied).bind(heartbeat)
        .execute(&mut *conn).await?;
    sqlx::query(
        "WITH minted AS (
             INSERT INTO finance_snapshot(org_id,cutoff,snapshot_id,items,allocations,settlements)
             SELECT $1,$2,$3,'[]','[]','[]'
             FROM finance_history_progress p JOIN finance_history_live_source() s
                 ON (s.id,s.timeline)=(p.stream_id,p.timeline)
             WHERE (p.org_id,p.stream_id,p.timeline)=($1,$4,$5)
                AND p.covered_from<$2 AND s.heartbeat_at>$2 AND p.applied_lsn >= $6::text::pg_lsn
                AND p.failed_lsn IS NULL
             ON CONFLICT (org_id,cutoff) DO NOTHING RETURNING org_id,cutoff,snapshot_id
         )
         INSERT INTO finance_history_cutoff(org_id,cutoff,snapshot_id,stream_id,timeline,through_lsn)
         SELECT org_id,cutoff,snapshot_id,$4,$5,$6::text::pg_lsn FROM minted",
    ).bind(org).bind(cutoff).bind(Uuid::now_v7()).bind(stream).bind(timeline).bind(through)
        .execute(conn).await?;
    Ok(())
}

#[cfg(test)]
mod wal_tests {
    use super::*;

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires a disposable PostgreSQL server with wal_level=logical"]
    async fn projects_real_wal_and_preserves_an_issued_cutoff_on_restart(db: PgPool) -> Result<()> {
        let org = Uuid::new_v4();
        let baseline_item = Uuid::new_v4();
        insert_item(&db, org, baseline_item).await?;
        let slot = format!("finance_test_{}", Uuid::new_v4().simple());
        let baseline: String = sqlx::query_scalar(
            "SELECT lsn::text FROM pg_create_logical_replication_slot($1::text::name, 'pgoutput')",
        )
        .bind(&slot)
        .fetch_one(&db)
        .await?;
        let result = verify_projection(&db, org, baseline_item, &slot, &baseline).await;
        sqlx::query("SELECT pg_drop_replication_slot($1::text::name)")
            .bind(&slot)
            .execute(&db)
            .await?;
        result
    }

    async fn insert_item(db: &PgPool, org: Uuid, item: Uuid) -> Result<()> {
        sqlx::query(
            "INSERT INTO clearing_item (org_id,id,kind,partner_id,book,side,currency,amount_minor)
             VALUES ($1,$2,'trade',$3,'customer','debit','CNY',100)",
        )
        .bind(org)
        .bind(item)
        .bind(Uuid::new_v4())
        .execute(db)
        .await?;
        Ok(())
    }

    async fn verify_projection(
        db: &PgPool,
        org: Uuid,
        baseline_item: Uuid,
        slot: &str,
        baseline: &str,
    ) -> Result<()> {
        let mut exporter = db.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *exporter)
            .await?;
        let snapshot: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
            .fetch_one(&mut *exporter)
            .await?;
        let timeline = source(&mut exporter).await?.timeline;
        bootstrap(db, slot, &snapshot, baseline, timeline).await?;
        exporter.commit().await?;

        let item = Uuid::new_v4();
        insert_item(db, org, item).await?;
        let cutoff: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(db)
            .await?;
        let mut conn = db.acquire().await?;
        ensure!(
            matches!(issue(&mut conn, org, cutoff).await, Err(error) if error.code == "HISTORY_PROJECTION_PENDING"),
            "issued a cutoff before a WAL barrier"
        );

        let first = step(&mut conn).await?;
        let position = first["applied_lsn"]
            .as_str()
            .context("missing applied LSN")?;
        let position = position.parse::<Lsn>()?;
        ensure!(position > baseline.parse()?, "projection did not advance");
        ensure!(
            slot_position(&mut conn, slot).await? == position,
            "slot did not acknowledge the durable position"
        );
        let projected: Vec<(Uuid, bool)> = sqlx::query_as(
            "SELECT entry_id,is_baseline FROM finance_history_entry
             WHERE org_id=$1 AND entry_kind='item' AND committed_at <= $2 ORDER BY is_baseline DESC",
        )
        .bind(org)
        .bind(cutoff)
        .fetch_all(&mut *conn)
        .await?;
        ensure!(
            projected == [(baseline_item, true), (item, false)],
            "baseline and WAL entries were not both projected before the cutoff"
        );
        issue(&mut conn, org, cutoff)
            .await
            .map_err(|error| anyhow::anyhow!(error.code))?;
        let query = "SELECT snapshot_id,through_lsn::text FROM finance_history_cutoff
                     WHERE org_id=$1 AND cutoff=$2";
        let issued_cutoff = || {
            sqlx::query_as::<_, (Uuid, String)>(query)
                .bind(org)
                .bind(cutoff)
        };
        let issued = issued_cutoff().fetch_one(&mut *conn).await?;
        // Fill the remaining quota without depending on the wall clock crossing a minute.
        sqlx::query("UPDATE finance_history_issue_window SET issued=60,minute=date_trunc('minute',now())+interval '1 minute' WHERE org_id=$1")
            .bind(org).execute(&mut *conn).await?;
        let other_cutoff = cutoff - chrono::Duration::microseconds(1);
        let rejected = issue(&mut conn, org, other_cutoff).await.unwrap_err();
        ensure!(rejected.code == "HISTORY_SNAPSHOT_RATE_LIMIT");
        let orphan: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM finance_snapshot WHERE org_id=$1 AND cutoff=$2)",
        )
        .bind(org)
        .bind(other_cutoff)
        .fetch_one(&mut *conn)
        .await?;
        ensure!(!orphan, "rate-limited snapshot was committed");
        conn.close().await?;

        let mut restarted = db.acquire().await?;
        let next = step(&mut restarted).await?;
        let next = next["applied_lsn"].as_str().context("missing next LSN")?;
        ensure!(next.parse::<Lsn>()? > position, "restart did not advance");
        let entries: i64 = sqlx::query_scalar("SELECT count(*) FROM finance_history_entry")
            .fetch_one(&mut *restarted)
            .await?;
        ensure!(entries == 2, "restart changed the projected entries");
        issue(&mut restarted, org, cutoff)
            .await
            .map_err(|error| anyhow::anyhow!(error.code))?;
        ensure!(
            issued_cutoff().fetch_one(&mut *restarted).await? == issued,
            "restart changed an issued cutoff"
        );
        Ok(())
    }
}
