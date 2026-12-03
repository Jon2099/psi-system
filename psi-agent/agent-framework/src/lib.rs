pub mod clarification;
pub mod context;
pub mod model;
pub mod policy;
pub mod recall;
pub mod run;
pub mod task;
pub use psi_nl_time as time;

use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::num::NonZeroUsize;
use std::{future::Future, time::Duration};

#[derive(Clone, Copy)]
pub struct Deadline(pub DateTime<Utc>);

impl Deadline {
    pub fn remaining(self) -> Option<Duration> {
        let remaining = (self.0 - Utc::now()).to_std().ok()?;
        (!remaining.is_zero()).then_some(remaining)
    }

    pub async fn within<T>(self, limit: Duration, future: impl Future<Output = T>) -> Option<T> {
        tokio::time::timeout(self.remaining()?.min(limit), future)
            .await
            .ok()
    }
}

#[derive(Clone, Copy)]
pub struct Position {
    pub step: i16,
    pub index: usize,
}

/// Host-owned tool execution supplies authorization, persistence and budget reservations.
pub trait ToolPort<Call: Sync>: Sync {
    type Identity: Ord;
    type Receipt: Send;
    type Error: Send;

    fn identity(&self, call: &Call) -> Self::Identity;

    /// Record the ordered calls at this step, including an empty end marker.
    /// An identical replay costs nothing. A different plan at the same step conflicts.
    fn reserve<'a>(
        &'a self,
        step: i16,
        plan: &'a [Call],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'a;

    fn execute<'a>(
        &'a self,
        position: Position,
        call: &'a Call,
    ) -> impl Future<Output = Result<Self::Receipt, Self::Error>> + Send + 'a;

    fn aborts(&self, error: &Self::Error) -> bool;

    /// Whether exhaustion after a completed batch permits delivering partial results.
    fn exhausted(&self, _error: &Self::Error) -> bool {
        false
    }
}

#[derive(Clone, Copy)]
pub struct DriveOptions {
    pub concurrency: NonZeroUsize,
}

impl Default for DriveOptions {
    fn default() -> Self {
        Self {
            concurrency: NonZeroUsize::new(3).unwrap(),
        }
    }
}

/// Reserve a validated batch, then execute independent calls with bounded concurrency.
/// Preserve plan order so every dependent batch gets the same call IDs when replayed.
pub async fn drive<Call: Sync, Port: ToolPort<Call>>(
    step: i16,
    plan: &[Call],
    port: &Port,
) -> Result<Vec<Result<Port::Receipt, Port::Error>>, Port::Error> {
    drive_with_options(step, plan, port, DriveOptions::default()).await
}

pub async fn drive_with_options<Call: Sync, Port: ToolPort<Call>>(
    step: i16,
    plan: &[Call],
    port: &Port,
    options: DriveOptions,
) -> Result<Vec<Result<Port::Receipt, Port::Error>>, Port::Error> {
    port.reserve(step, plan).await?;
    let mut results: Vec<_> = (0..plan.len()).map(|_| None).collect();
    let mut calls = plan.iter().enumerate();
    let mut pending = FuturesUnordered::new();
    for (index, call) in calls.by_ref().take(options.concurrency.get()) {
        pending.push(execute(port, Position { step, index }, call));
    }
    while let Some((index, result)) = pending.next().await {
        match result {
            Err(error) if port.aborts(&error) => return Err(error),
            result => results[index] = Some(result),
        }
        if let Some((index, call)) = calls.next() {
            pending.push(execute(port, Position { step, index }, call));
        }
    }
    Ok(results
        .into_iter()
        .map(|result| result.expect("all tool calls settled"))
        .collect())
}

async fn execute<Call: Sync, Port: ToolPort<Call>>(
    port: &Port,
    position: Position,
    call: &Call,
) -> (usize, Result<Port::Receipt, Port::Error>) {
    (position.index, port.execute(position, call).await)
}

#[derive(Debug)]
pub struct BatchError<E> {
    pub step: i16,
    pub error: E,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BatchOutcome {
    Completed,
    Exhausted { step: i16 },
}

/// Replay from the first batch. The port returns the usable receipts for recorded
/// positions. The domain callback observes a complete batch before proposing more work.
/// An empty continuation records normal completion. Returning `None` stops immediately,
/// for example when current permissions require new input before more tools may run.
pub async fn drive_batches<Call: Sync, Port: ToolPort<Call>>(
    first_step: i16,
    batch: Vec<Call>,
    port: &Port,
    decide: impl FnMut(
        Vec<(Call, Result<Port::Receipt, Port::Error>)>,
    ) -> Result<Option<Vec<Call>>, Port::Error>,
) -> Result<(), BatchError<Port::Error>> {
    drive_batches_inner(
        first_step,
        batch,
        port,
        DriveOptions::default(),
        decide,
        |_| false,
    )
    .await
    .map(|_| ())
}

pub async fn drive_batches_with_options<Call: Sync, Port: ToolPort<Call>>(
    first_step: i16,
    batch: Vec<Call>,
    port: &Port,
    options: DriveOptions,
    decide: impl FnMut(
        Vec<(Call, Result<Port::Receipt, Port::Error>)>,
    ) -> Result<Option<Vec<Call>>, Port::Error>,
) -> Result<BatchOutcome, BatchError<Port::Error>> {
    drive_batches_inner(first_step, batch, port, options, decide, |error| {
        port.exhausted(error)
    })
    .await
}

async fn drive_batches_inner<Call: Sync, Port: ToolPort<Call>>(
    first_step: i16,
    mut batch: Vec<Call>,
    port: &Port,
    options: DriveOptions,
    mut decide: impl FnMut(
        Vec<(Call, Result<Port::Receipt, Port::Error>)>,
    ) -> Result<Option<Vec<Call>>, Port::Error>,
    exhausted: impl Fn(&Port::Error) -> bool,
) -> Result<BatchOutcome, BatchError<Port::Error>> {
    let mut step = first_step;
    let mut submitted = batch
        .iter()
        .map(|call| port.identity(call))
        .collect::<std::collections::BTreeSet<_>>();
    let outcome = loop {
        let result = match drive_with_options(step, &batch, port, options).await {
            Ok(result) => result,
            Err(error) => break Err(error),
        };
        if batch.is_empty() {
            break Ok(BatchOutcome::Completed);
        }
        let mut next = match decide(batch.into_iter().zip(result).collect()) {
            Ok(Some(next)) => next,
            Ok(None) => break Ok(BatchOutcome::Completed),
            Err(error) => break Err(error),
        };
        next.sort_by_cached_key(|call| port.identity(call));
        next.retain(|call| submitted.insert(port.identity(call)));
        batch = next;
        step += 1;
    };
    match outcome {
        Err(error) if step != first_step && exhausted(&error) => {
            Ok(BatchOutcome::Exhausted { step })
        }
        Err(error) => Err(BatchError { step, error }),
        Ok(outcome) => Ok(outcome),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::{collections::BTreeMap, sync::Mutex};

    #[derive(Default)]
    struct Port {
        deny: bool,
        deny_continuation: bool,
        started: AtomicUsize,
        active: AtomicUsize,
        peak: AtomicUsize,
    }

    impl ToolPort<u64> for Port {
        type Identity = u64;
        type Receipt = u64;
        type Error = &'static str;

        fn identity(&self, call: &u64) -> u64 {
            *call
        }

        async fn reserve(&self, step: i16, _: &[u64]) -> Result<(), Self::Error> {
            if self.deny || (self.deny_continuation && step > 0) {
                Err("budget")
            } else {
                Ok(())
            }
        }

        async fn execute(&self, _: Position, call: &u64) -> Result<u64, Self::Error> {
            self.started.fetch_add(1, SeqCst);
            let active = self.active.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(active, SeqCst);
            tokio::time::sleep(Duration::from_millis(*call)).await;
            self.active.fetch_sub(1, SeqCst);
            Ok(*call)
        }

        fn aborts(&self, _: &Self::Error) -> bool {
            true
        }

        fn exhausted(&self, error: &Self::Error) -> bool {
            *error == "budget"
        }
    }

    #[tokio::test]
    async fn batch_reservation_precedes_dispatch_and_parallel_results_keep_order() {
        let calls = [30, 20, 10, 5];
        let denied = Port {
            deny: true,
            ..Port::default()
        };
        assert_eq!(drive(0, &calls, &denied).await.unwrap_err(), "budget");
        assert_eq!(denied.started.load(SeqCst), 0);

        let allowed = Port::default();
        let receipts = drive(0, &calls, &allowed).await.unwrap();
        assert_eq!(receipts, calls.map(Ok));
        assert_eq!(allowed.peak.load(SeqCst), 3);

        let serial = Port::default();
        let options = DriveOptions {
            concurrency: NonZeroUsize::MIN,
        };
        assert_eq!(
            drive_with_options(0, &calls, &serial, options)
                .await
                .unwrap(),
            calls.map(Ok)
        );
        assert_eq!(serial.peak.load(SeqCst), 1);
    }

    #[tokio::test]
    async fn only_a_later_budget_failure_allows_partial_delivery() {
        let port = Port {
            deny_continuation: true,
            ..Port::default()
        };
        let options = DriveOptions::default();
        let outcome = drive_batches_with_options(0, vec![1], &port, options, |_| Ok(Some(vec![2])))
            .await
            .unwrap();
        assert_eq!(outcome, BatchOutcome::Exhausted { step: 1 });
        assert_eq!(port.started.load(SeqCst), 1);

        let Err(failure) =
            drive_batches_with_options(1, vec![1], &port, options, |_| unreachable!()).await
        else {
            panic!("the first batch must fit the budget");
        };
        assert_eq!(failure.error, "budget");
        assert_eq!(port.started.load(SeqCst), 1);
    }

    #[derive(Default)]
    struct ReplayPort {
        plans: Mutex<BTreeMap<i16, Vec<u64>>>,
        receipts: Mutex<BTreeMap<(i16, usize), u64>>,
        sends: AtomicUsize,
    }

    impl ToolPort<u64> for ReplayPort {
        type Identity = u64;
        type Receipt = u64;
        type Error = &'static str;

        fn identity(&self, call: &u64) -> u64 {
            *call
        }

        async fn reserve(&self, step: i16, calls: &[u64]) -> Result<(), Self::Error> {
            let mut plans = self.plans.lock().unwrap();
            let agreed = plans.entry(step).or_insert_with(|| calls.to_vec());
            if *agreed != calls {
                return Err("changed plan");
            }
            Ok(())
        }

        async fn execute(&self, at: Position, call: &u64) -> Result<u64, Self::Error> {
            let mut receipts = self.receipts.lock().unwrap();
            Ok(*receipts.entry((at.step, at.index)).or_insert_with(|| {
                self.sends.fetch_add(1, SeqCst);
                *call
            }))
        }

        fn aborts(&self, _: &Self::Error) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn dependent_batches_replay_the_same_positions_and_reuse_receipts() {
        let port = ReplayPort::default();
        let interrupted = drive_batches(1, vec![7, 2], &port, |rows| {
            if rows[0].0 == 7 {
                Ok(Some(vec![8, 3, 2, 8]))
            } else {
                Err("interrupted after receipts")
            }
        })
        .await
        .unwrap_err();
        assert_eq!(interrupted.step, 2);
        assert_eq!(port.sends.load(SeqCst), 4);
        let mut order = Vec::new();
        drive_batches(1, vec![7, 2], &port, |rows| {
            let calls = rows
                .into_iter()
                .map(|(call, receipt)| {
                    assert_eq!(call, receipt.unwrap());
                    call
                })
                .collect::<Vec<_>>();
            let next = if calls[0] == 7 { vec![3, 8, 2] } else { vec![] };
            order.push(calls);
            Ok(Some(next))
        })
        .await
        .unwrap();
        assert_eq!(order, [vec![7, 2], vec![3, 8]]);
        assert_eq!(port.sends.load(SeqCst), 4);
        assert!(port.plans.lock().unwrap()[&3].is_empty());

        let rejected = drive_batches(1, vec![7, 2], &port, |_| Ok(Some(vec![])))
            .await
            .unwrap_err();
        assert_eq!((rejected.step, rejected.error), (2, "changed plan"));

        let extended = drive_batches(1, vec![7, 2], &port, |rows| {
            Ok(Some(if rows[0].0 == 7 { vec![3, 8] } else { vec![9] }))
        })
        .await
        .unwrap_err();
        assert_eq!((extended.step, extended.error), (3, "changed plan"));
        assert_eq!(port.sends.load(SeqCst), 4);
    }

    #[tokio::test]
    async fn early_stop_leaves_the_next_step_unclaimed_and_can_shorten_a_replay() {
        let port = ReplayPort::default();
        drive_batches(1, vec![7], &port, |_| Ok(None))
            .await
            .unwrap();
        drive_batches(1, vec![7], &port, |rows| {
            Ok(Some(if rows[0].0 == 7 { vec![8] } else { vec![] }))
        })
        .await
        .unwrap();
        let mut visited = Vec::new();
        drive_batches(1, vec![7], &port, |rows| {
            visited.push(rows[0].0);
            Ok(None)
        })
        .await
        .unwrap();
        assert_eq!(visited, [7]);
        assert_eq!(port.sends.load(SeqCst), 2);
    }
}
