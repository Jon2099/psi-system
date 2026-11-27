mod probe;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tolerance {
    warn_ms: u64,
    stop_ms: u64,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    clock_skew_tolerance: Tolerance,
    sample_interval_ms: u64,
    stale_after_ms: u64,
    probe_timeout_ms: u64,
    database_rtt_limit_ms: u64,
    reference_max_age_seconds: u64,
    recovery_samples: u32,
}

#[derive(Deserialize)]
struct Config {
    clock: Settings,
}

#[derive(Clone, Copy)]
struct Time {
    monotonic: Instant,
    wall: f64,
}

impl Time {
    fn now() -> Self {
        Self {
            monotonic: Instant::now(),
            wall: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs_f64())
                .unwrap_or_default(),
        }
    }

    fn stepped(self, next: Self, threshold_seconds: f64) -> bool {
        let wall_elapsed = next.wall - self.wall;
        let monotonic_elapsed = next
            .monotonic
            .saturating_duration_since(self.monotonic)
            .as_secs_f64();
        (wall_elapsed - monotonic_elapsed).abs() >= threshold_seconds
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Starting,
    Healthy,
    Recovering,
    NodeUnavailable,
    NodeSkew,
    WallStep,
    DatabaseUnavailable,
    DatabaseSkew,
    Stale,
    Held,
}

#[derive(Clone, Copy, Default)]
struct Evidence {
    node_bound: Option<f64>,
    database_bound: Option<f64>,
    reference_age: Option<f64>,
}

struct Sample {
    at: Time,
    state: State,
    consecutive: u32,
    evidence: Evidence,
}

struct Guard {
    settings: Settings,
    chronyc: PathBuf,
    chrony_host: String,
    hold_file: Option<PathBuf>,
    sample: Mutex<Sample>,
}

#[derive(Clone, Default)]
pub struct Clock(Option<Arc<Guard>>);

pub struct Health {
    pub enabled: bool,
    pub healthy: bool,
    pub warning: bool,
    pub node_bound_seconds: Option<f64>,
    pub database_bound_seconds: Option<f64>,
    pub sample_age_seconds: Option<f64>,
    pub reference_age_seconds: Option<f64>,
}

fn seconds(ms: u64) -> f64 {
    Duration::from_millis(ms).as_secs_f64()
}

impl Clock {
    pub fn load() -> Result<Self> {
        let Some(chronyc) = std::env::var_os("PSI_CLOCK_CHRONYC") else {
            ensure!(
                std::env::var_os("PSI_CLOCK_CONFIG").is_none()
                    && std::env::var_os("PSI_CLOCK_HOLD_FILE").is_none()
                    && std::env::var_os("PSI_CLOCK_CHRONY_HOST").is_none(),
                "PSI_CLOCK_CHRONYC is required when clock options are set"
            );
            return Ok(Self::default());
        };
        let chronyc = PathBuf::from(chronyc);
        let chrony_host =
            std::env::var("PSI_CLOCK_CHRONY_HOST").context("PSI_CLOCK_CHRONY_HOST is required")?;
        ensure!(
            chronyc.is_absolute() && !chrony_host.is_empty(),
            "clock program must be an absolute path and chrony host must be set"
        );
        let source = if let Some(path) = std::env::var_os("PSI_CLOCK_CONFIG") {
            std::fs::read_to_string(path)?
        } else {
            include_str!("../../../config/default.toml").into()
        };
        let Config { clock: settings } =
            toml::from_str(&source).context("invalid clock configuration")?;
        let tolerance = settings.clock_skew_tolerance;
        ensure!(
            tolerance.warn_ms > 0
                && tolerance.warn_ms < tolerance.stop_ms
                && settings.sample_interval_ms > 0
                && settings.stale_after_ms > settings.sample_interval_ms
                && settings.probe_timeout_ms > 0
                && settings.database_rtt_limit_ms > 0
                && settings.database_rtt_limit_ms <= settings.probe_timeout_ms
                && settings.reference_max_age_seconds > 0
                && settings.recovery_samples > 0,
            "invalid clock thresholds or sampling interval"
        );
        Ok(Self(Some(Arc::new(Guard {
            settings,
            chronyc,
            chrony_host,
            hold_file: std::env::var_os("PSI_CLOCK_HOLD_FILE").map(PathBuf::from),
            sample: Mutex::new(Sample {
                at: Time::now(),
                state: State::Starting,
                consecutive: 0,
                evidence: Evidence::default(),
            }),
        }))))
    }

    pub fn healthy(&self) -> bool {
        self.health().healthy
    }

    pub fn health(&self) -> Health {
        let Some(guard) = &self.0 else {
            return Health {
                enabled: false,
                healthy: true,
                warning: false,
                node_bound_seconds: None,
                database_bound_seconds: None,
                sample_age_seconds: None,
                reference_age_seconds: None,
            };
        };
        guard.health(Time::now())
    }

    pub async fn run(&self, db: &PgPool, shutdown: impl Future<Output = ()>) {
        let Some(guard) = &self.0 else { return };
        let probe_db = PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy_with(db.connect_options().as_ref().clone());
        let mut interval =
            tokio::time::interval(Duration::from_millis(guard.settings.sample_interval_ms));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _=&mut shutdown=>return,
                _=interval.tick()=>{}
            }
            let started = Time::now();
            let (state, evidence) = tokio::select! {
                _=&mut shutdown=>return,
                result=guard.check(&probe_db)=>result,
            };
            guard.observe(started, Time::now(), state, evidence);
        }
    }
}

impl Guard {
    fn set_state(sample: &mut Sample, state: State) {
        if sample.state != state {
            tracing::info!(previous=?sample.state,current=?state,"clock health changed");
            sample.state = state;
        }
    }

    fn health(&self, now: Time) -> Health {
        let mut sample = self.sample.lock().expect("clock state");
        let age = now
            .monotonic
            .saturating_duration_since(sample.at.monotonic)
            .as_secs_f64();
        if sample
            .at
            .stepped(now, seconds(self.settings.clock_skew_tolerance.warn_ms))
        {
            sample.consecutive = 0;
            Self::set_state(&mut sample, State::WallStep);
        } else if age >= seconds(self.settings.stale_after_ms) {
            sample.consecutive = 0;
            Self::set_state(&mut sample, State::Stale);
        }
        let warn = seconds(self.settings.clock_skew_tolerance.warn_ms);
        let evidence = sample.evidence;
        Health {
            enabled: true,
            healthy: sample.state == State::Healthy,
            warning: [evidence.node_bound, evidence.database_bound]
                .into_iter()
                .flatten()
                .any(|error| error >= warn),
            node_bound_seconds: evidence.node_bound,
            database_bound_seconds: evidence.database_bound,
            sample_age_seconds: (sample.state != State::Starting).then_some(age),
            reference_age_seconds: evidence.reference_age,
        }
    }

    fn observe(&self, start: Time, at: Time, mut result: State, evidence: Evidence) {
        let mut sample = self.sample.lock().expect("clock state");
        let threshold = seconds(self.settings.clock_skew_tolerance.warn_ms);
        if sample.at.stepped(at, threshold) || start.stepped(at, threshold) {
            result = State::WallStep;
        }
        if at
            .monotonic
            .saturating_duration_since(sample.at.monotonic)
            .as_secs_f64()
            >= seconds(self.settings.stale_after_ms)
        {
            sample.consecutive = 0;
            Self::set_state(&mut sample, State::Stale);
        }
        sample.at = at;
        sample.evidence = evidence;
        let warn = [evidence.node_bound, evidence.database_bound]
            .into_iter()
            .flatten()
            .any(|error| error >= threshold);
        if result == State::Healthy && (sample.state == State::Healthy || !warn) {
            sample.consecutive = sample.consecutive.saturating_add(1);
            if sample.consecutive < self.settings.recovery_samples {
                result = State::Recovering;
            }
        } else {
            if result == State::Healthy {
                result = State::Recovering;
            }
            sample.consecutive = 0;
        }
        Self::set_state(&mut sample, result);
    }
}

#[cfg(test)]
mod tests;
