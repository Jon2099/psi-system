use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, SemaphorePermit};

const WINDOW: Duration = Duration::from_secs(60);
const QUOTA: u16 = 600;
const SOURCE_QUOTA: u16 = 120;

struct Window {
    started: Instant,
    total: u16,
    by_source: HashMap<String, u16>,
}

pub struct Limit {
    slots: Semaphore,
    window: Mutex<Window>,
}

impl Limit {
    pub fn new() -> Self {
        Self {
            slots: Semaphore::new(4),
            window: Mutex::new(Window {
                started: Instant::now(),
                total: 0,
                by_source: HashMap::new(),
            }),
        }
    }

    pub fn acquire(&self, source: Option<String>) -> Result<SemaphorePermit<'_>, u64> {
        self.acquire_at(Instant::now(), source)
    }

    fn acquire_at(&self, now: Instant, source: Option<String>) -> Result<SemaphorePermit<'_>, u64> {
        let permit = self.slots.try_acquire().map_err(|_| 1u64)?;
        let mut window = self.window.lock().map_err(|_| 1u64)?;
        let elapsed = now.saturating_duration_since(window.started);
        if elapsed >= WINDOW {
            window.started = now;
            window.total = 0;
            window.by_source.clear();
        }
        let retry_after = || {
            WINDOW
                .saturating_sub(elapsed)
                .as_millis()
                .div_ceil(1000)
                .max(1) as u64
        };
        if window.total == QUOTA {
            return Err(retry_after());
        }
        if let Some(source) = source {
            let source_total = window.by_source.entry(source).or_default();
            if *source_total == SOURCE_QUOTA {
                return Err(retry_after());
            }
            *source_total += 1;
        }
        window.total += 1;
        Ok(permit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_concurrency_and_reopens_the_quota_after_one_window() {
        let limit = Limit::new();
        let now = limit.window.lock().unwrap().started;
        let permits = (0..4)
            .map(|_| limit.acquire_at(now, None).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(limit.acquire_at(now, None).unwrap_err(), 1);
        drop(permits);
        for _ in 4..QUOTA {
            drop(limit.acquire_at(now, None).unwrap());
        }
        let cutoff = now + WINDOW;
        assert_eq!(
            limit
                .acquire_at(cutoff - Duration::from_millis(10), None)
                .unwrap_err(),
            1
        );
        assert!(limit.acquire_at(cutoff, None).is_ok());
    }
    #[test]
    fn stopping_one_source_does_not_consume_the_shared_budget() {
        let limit = Limit::new();
        for _ in 0..SOURCE_QUOTA {
            drop(limit.acquire(Some("trusted-one".into())).unwrap());
        }
        assert!(limit.acquire(Some("trusted-one".into())).is_err());
        assert!(limit.acquire(Some("trusted-two".into())).is_ok());
    }
}
