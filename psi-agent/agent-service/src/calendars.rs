use crate::{
    auth::digest,
    configuration::{Feed, Topic},
};
use anyhow::{Result, ensure};
use chrono_tz::Tz;
use futures_util::{StreamExt, pin_mut};
use psi_agent_framework::time::AccountingPeriod;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, types::Json};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Calendars {
    schema_version: u8,
    revision: i64,
    overrides: BTreeMap<String, Calendar>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Calendar {
    timezone: Tz,
    week_start: i16,
    #[serde(default)]
    periods: Vec<AccountingPeriod>,
}

impl Default for Calendar {
    fn default() -> Self {
        Self {
            timezone: chrono_tz::Asia::Shanghai,
            week_start: 0,
            periods: vec![],
        }
    }
}

impl Calendars {
    async fn apply(self, db: &PgPool) -> Result<()> {
        ensure!(
            self.schema_version == 1 && self.revision > 1,
            "invalid calendar revision"
        );
        let mut calendars = BTreeMap::new();
        for (key, mut calendar) in self.overrides {
            let org = Uuid::parse_str(&key)
                .map_err(|_| anyhow::anyhow!("invalid calendar organization"))?;
            calendar.periods.sort_unstable_by_key(|period| period.start);
            ensure!(
                !org.is_nil()
                    && (0..=6).contains(&calendar.week_start)
                    && calendar.periods.len() <= 120
                    && calendar.periods.iter().all(|period| {
                        (1..=366).contains(&(period.end - period.start).num_days())
                    })
                    && calendar
                        .periods
                        .windows(2)
                        .all(|pair| pair[0].end <= pair[1].start)
                    && calendars.insert(org, calendar).is_none(),
                "invalid calendar override"
            );
        }
        let canonical = digest(serde_json::to_vec(&calendars)?);
        let mut tx = db.begin().await?;
        let (current, previous): (i64, Vec<u8>) = sqlx::query_as(
            "select revision,digest from agent_calendar_revision where singleton for update",
        )
        .fetch_one(&mut *tx)
        .await?;
        if self.revision < current {
            return Ok(());
        }
        if self.revision == current {
            ensure!(
                canonical == previous,
                "calendar revision has different content"
            );
            return Ok(());
        }
        let configured: Vec<Uuid> = sqlx::query_scalar(
            "select org_id from agent_tenant where calendar_revision<>1
             and (accounting_periods<>'[]' or timezone<>'Asia/Shanghai' or week_start<>0)",
        )
        .fetch_all(&mut *tx)
        .await?;
        for org in configured {
            calendars.entry(org).or_default();
        }
        for (org, calendar) in calendars {
            sqlx::query(
                "insert into agent_tenant(org_id,timezone,week_start,calendar_revision,accounting_periods)
                 values($1,$2,$3,$4,$5) on conflict (org_id) do update set timezone=excluded.timezone,
                 week_start=excluded.week_start,calendar_revision=excluded.calendar_revision,
                 accounting_periods=excluded.accounting_periods",
            )
            .bind(org)
            .bind(calendar.timezone.name())
            .bind(calendar.week_start)
            .bind(self.revision)
            .bind(Json(calendar.periods))
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("update agent_calendar_revision set revision=$1,digest=$2 where singleton")
            .bind(self.revision)
            .bind(canonical)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!(revision = self.revision, "agent tenant calendars applied");
        Ok(())
    }
}

pub async fn watch(feed: &Feed, db: &PgPool) {
    let updates = feed.updates(Topic::Calendars);
    pin_mut!(updates);
    while let Some(update) = updates.next().await {
        let applied = async {
            let raw = update?;
            let calendars: Calendars = toml::from_str(&raw)
                .map_err(|_| anyhow::anyhow!("invalid tenant calendar TOML"))?;
            calendars.apply(db).await
        }
        .await;
        if let Err(error) = applied {
            tracing::warn!(reason=%error,"agent calendars unavailable, preserving committed revision");
        }
    }
}
