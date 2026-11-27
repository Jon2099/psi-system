mod config;
pub use config::{Channel, Dispatcher};
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(FromRow)]
struct Delivery {
    org_id: Uuid,
    alert_id: Uuid,
    channel: String,
    target_ref: String,
    status: String,
    attempts: i32,
    uncertain: bool,
    notice: Value,
    route_matches: bool,
    can_replay: bool,
    allowed: bool,
}

enum Outcome {
    Accepted,
    NotSent(&'static str, i32),
    Rejected(u16),
    Unknown(String, i32),
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> i32 {
    let Some(raw) = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|h| h.to_str().ok())
    else {
        return 0;
    };
    let seconds = raw
        .parse::<u64>()
        .ok()
        .or_else(|| {
            httpdate::parse_http_date(raw)
                .ok()
                .and_then(|t| t.duration_since(std::time::SystemTime::now()).ok())
                .map(|d| d.as_secs() + 1)
        })
        .unwrap_or(0);
    i32::try_from(seconds).unwrap_or(i32::MAX)
}

impl Dispatcher {
    async fn send(&self, d: &Delivery, channel: Channel) -> Outcome {
        let target = &self.targets[&(d.org_id, channel, d.target_ref.clone())];
        let key = format!(
            "psi-alert/{}/{}/{}/{}",
            d.org_id, d.alert_id, d.channel, d.target_ref
        );
        let mut request = self
            .client
            .post(&target.endpoint)
            .header("Idempotency-Key", key)
            .json(&target.body(&d.notice));
        if let Some(token) = &target.bearer_token {
            request = request.bearer_auth(token)
        }
        match request.send().await {
            Ok(r) if r.status().is_success() => Outcome::Accepted,
            Ok(r) if r.status().as_u16() == 429 => {
                Outcome::NotSent("HTTP_429", retry_after(r.headers()))
            }
            Ok(r)
                if matches!(
                    r.status().as_u16(),
                    400 | 401 | 403 | 404 | 405 | 413 | 415 | 422
                ) =>
            {
                Outcome::Rejected(r.status().as_u16())
            }
            Ok(r) => Outcome::Unknown(
                format!("HTTP_{}", r.status().as_u16()),
                retry_after(r.headers()),
            ),
            Err(e) if e.is_connect() => Outcome::NotSent("CONNECT_FAILED", 0),
            Err(_) => Outcome::Unknown("NO_RECEIPT".into(), 0),
        }
    }

    pub async fn deliver_next(
        &self,
        db: &PgPool,
        channel: Channel,
        clock: &psi_clock::Clock,
    ) -> sqlx::Result<bool> {
        let mut tx = db.begin().await?;
        let item: Option<Delivery> = sqlx::query_as(include_str!("claim.sql"))
            .bind(sqlx::types::Json(&self.bindings))
            .bind(channel.name())
            .bind(psi_domain::EXPIRY_ALERT_ROLES)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(d) = item else { return Ok(false) };
        let uncertain = d.uncertain || d.status == "sending";
        let cause = if !d.route_matches {
            Some("TARGET_CHANGED")
        } else if !d.allowed {
            Some("ALERT_OR_GRANT_INACTIVE")
        } else if uncertain && !d.can_replay {
            Some("UNCONFIRMED_DELIVERY")
        } else if d.attempts >= 12 {
            Some("ATTEMPT_LIMIT")
        } else {
            None
        };
        if let Some(reason) = cause {
            sqlx::query("UPDATE alert_delivery SET status=$5,last_error=$6,uncertain=$7,attempt_id=NULL,lease_until=NULL
                WHERE (org_id,alert_id,channel,target_ref)=($1,$2,$3,$4)")
                .bind(d.org_id).bind(d.alert_id).bind(&d.channel).bind(&d.target_ref)
                .bind(if uncertain{"review"}else{"stopped"}).bind(reason).bind(uncertain).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(true);
        }
        let attempt = Uuid::now_v7();
        sqlx::query("UPDATE alert_delivery SET status='sending',attempts=attempts+1,attempt_id=$5,
            lease_until=clock_timestamp()+interval '45 seconds',first_attempt_at=coalesce(first_attempt_at,clock_timestamp()),uncertain=$6
            WHERE (org_id,alert_id,channel,target_ref)=($1,$2,$3,$4)")
            .bind(d.org_id).bind(d.alert_id).bind(&d.channel).bind(&d.target_ref).bind(attempt).bind(uncertain)
            .execute(&mut *tx).await?;
        if !clock.healthy() {
            return Ok(false);
        }
        tx.commit().await?;
        if !clock.healthy() {
            return Ok(false);
        }
        let (mut status, reason, unknown, delay) = match self.send(&d, channel).await {
            Outcome::Accepted => ("sent", None, false, 0),
            Outcome::NotSent(reason, delay) => ("failed", Some(reason.into()), uncertain, delay),
            Outcome::Rejected(code) => (
                if uncertain { "review" } else { "stopped" },
                Some(format!("HTTP_{code}")),
                uncertain,
                0,
            ),
            Outcome::Unknown(reason, delay) => (
                if d.can_replay { "failed" } else { "review" },
                Some(reason),
                true,
                delay,
            ),
        };
        if !clock.healthy() {
            return Ok(false);
        }
        if status == "failed" && d.attempts + 1 >= 12 {
            status = if unknown { "review" } else { "stopped" };
        }
        sqlx::query("UPDATE alert_delivery SET status=$6,last_error=$7,uncertain=$8,lease_until=NULL,attempt_id=NULL,
            sent_at=CASE WHEN $6='sent' THEN clock_timestamp() ELSE NULL END,
            next_attempt_at=clock_timestamp()+make_interval(secs=>greatest($9::integer,least(3600,1<<least(attempts-attempts_at_review,12))))
            WHERE (org_id,alert_id,channel,target_ref,attempt_id)=($1,$2,$3,$4,$5)")
            .bind(d.org_id).bind(d.alert_id).bind(&d.channel).bind(&d.target_ref).bind(attempt).bind(status)
            .bind(reason).bind(unknown).bind(delay).execute(db).await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
