use super::{Evidence, Guard, State, Time, seconds};
use sqlx::PgPool;
use std::time::Duration;

struct Tracking {
    reference_at: f64,
    correction: f64,
    uncertainty: f64,
}

fn tracking(data: &[u8]) -> Option<Tracking> {
    let csv = std::str::from_utf8(data).ok()?.trim();
    let fields: Vec<_> = csv.split(',').collect();
    if fields.len() != 14
        || fields[13] != "Normal"
        || matches!(fields[0], "00000000" | "7F7F0101")
        || !(1..=15).contains(&fields[2].parse::<u8>().ok()?)
    {
        return None;
    }
    let finite = |index: usize| fields[index].parse::<f64>().ok().filter(|v| v.is_finite());
    let reference_at = finite(3)?;
    let correction = finite(4)?;
    let root_delay = finite(10)?;
    let dispersion = finite(11)?;
    (reference_at > 0.0 && root_delay >= 0.0 && dispersion >= 0.0).then_some(Tracking {
        reference_at,
        correction,
        uncertainty: dispersion + root_delay * 0.5,
    })
}

impl Guard {
    pub(super) async fn check(&self, db: &PgPool) -> (State, Evidence) {
        let mut evidence = Evidence::default();
        if self
            .hold_file
            .as_ref()
            .is_some_and(|path| path.try_exists().unwrap_or(true))
        {
            return (State::Held, evidence);
        }
        let output = tokio::time::timeout(
            Duration::from_millis(self.settings.probe_timeout_ms),
            tokio::process::Command::new(&self.chronyc)
                .env("LC_ALL", "C")
                .args(["-n", "-c", "-h", &self.chrony_host, "tracking"])
                .kill_on_drop(true)
                .output(),
        )
        .await;
        let Ok(Ok(output)) = output else {
            return (State::NodeUnavailable, evidence);
        };
        let Some(node) = output
            .status
            .success()
            .then(|| tracking(&output.stdout))
            .flatten()
        else {
            return (State::NodeUnavailable, evidence);
        };
        let before = Time::now();
        let reference_age = before.wall + node.correction - node.reference_at;
        evidence.reference_age = Some(reference_age.max(0.0));
        if reference_age < -seconds(self.settings.clock_skew_tolerance.warn_ms)
            || reference_age > self.settings.reference_max_age_seconds as f64
        {
            return (State::NodeUnavailable, evidence);
        }
        let stop = seconds(self.settings.clock_skew_tolerance.stop_ms);
        let node_bound = node.correction.abs() + node.uncertainty;
        evidence.node_bound = node_bound.is_finite().then_some(node_bound);
        if node_bound >= stop {
            return (State::NodeSkew, evidence);
        }

        let rtt_limit = Duration::from_millis(self.settings.database_rtt_limit_ms);
        let database=tokio::time::timeout(rtt_limit,
            sqlx::query_as::<_,(f64,bool)>("SELECT extract(epoch from pg_catalog.clock_timestamp())::double precision,
                NOT pg_catalog.pg_is_in_recovery() AND current_setting('transaction_read_only')='off'")
                .fetch_one(db)).await;
        let Ok(Ok((database_wall, true))) = database else {
            return (State::DatabaseUnavailable, evidence);
        };
        let after = Time::now();
        let rtt = after.monotonic.duration_since(before.monotonic);
        if rtt > rtt_limit || !database_wall.is_finite() {
            return (State::DatabaseUnavailable, evidence);
        }
        if before.stepped(after, seconds(self.settings.clock_skew_tolerance.warn_ms)) {
            return (State::WallStep, evidence);
        }
        let half = rtt.as_secs_f64() * 0.5;
        let expected = before.wall + half + node.correction;
        let database_bound = (database_wall - expected).abs() + half + node.uncertainty;
        evidence.database_bound = database_bound.is_finite().then_some(database_bound);
        let state = if database_bound >= stop {
            State::DatabaseSkew
        } else {
            State::Healthy
        };
        (state, evidence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_signed_chrony_values_and_refuses_bad_sources() {
        let valid = "C0000201,192.0.2.1,2,1795789090.012345678,-0.250000000,0,0,0,0,0,0.010,0.002,64,Normal";
        let result = tracking(valid.as_bytes()).unwrap();
        assert_eq!(result.correction, -0.25);
        assert!((result.uncertainty - 0.007).abs() < f64::EPSILON);
        for bad in [
            valid.replace("Normal", "Not synchronised"),
            valid.replace("C0000201", "7F7F0101"),
            valid.replace("0.010", "NaN"),
            "error,506".into(),
        ] {
            assert!(tracking(bad.as_bytes()).is_none());
        }
    }
}
