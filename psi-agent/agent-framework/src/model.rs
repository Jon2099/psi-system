pub mod chat;
pub mod health;

use crate::Deadline;
use chrono::{TimeDelta, Utc};
use std::{future::Future, time::Duration};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Temporary,
    Throttled(u64),
    Configuration,
    Rejected,
    IncompatibleRequest,
    Output,
}

impl Failure {
    pub fn is_rejection(self) -> bool {
        matches!(self, Self::Rejected | Self::IncompatibleRequest)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Usage {
    pub input: Option<i32>,
    pub output: Option<i32>,
}

impl Usage {
    pub const ZERO: Self = Self {
        input: Some(0),
        output: Some(0),
    };
}

pub struct Response<T> {
    pub decision: T,
    pub usage: Usage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SendFailure {
    pub reason: Failure,
    pub usage: Usage,
}

impl From<Failure> for SendFailure {
    fn from(reason: Failure) -> Self {
        Self {
            reason,
            usage: Usage::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    NotSent,
    Completed,
    Failed(Failure),
    Timeout,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Receipt {
    pub outcome: Outcome,
    pub usage: Usage,
}

pub struct Limits {
    pub step_timeout: Duration,
    pub attempt_timeout: Duration,
    pub attempts: usize,
}

pub trait ModelPort: Sync {
    type Prepared: Send + Sync;
    type Decision: Send;
    type Error: Send;

    fn prepare(
        &self,
        alias: &str,
        deadline: Deadline,
    ) -> impl Future<Output = Result<Option<Self::Prepared>, Self::Error>> + Send;

    /// A previously recorded attempt at the same target returns false.
    fn reserve(
        &self,
        candidate: &Self::Prepared,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// Recheck the lease and permission to export the prepared input after reserving.
    fn authorize(
        &self,
        candidate: &Self::Prepared,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    fn send(
        &self,
        candidate: &mut Self::Prepared,
    ) -> impl Future<Output = Result<Response<Self::Decision>, SendFailure>> + Send;

    /// Persist the receipt. The host may reject a stale result after recording its usage.
    fn settle(
        &self,
        candidate: &Self::Prepared,
        receipt: Receipt,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Run the saved route in order. A successful empty decision still terminates fallback.
pub async fn infer<P: ModelPort>(
    order: &[String],
    run_deadline: Deadline,
    limits: Limits,
    port: &P,
) -> Result<Option<P::Decision>, P::Error> {
    let now = Utc::now();
    let deadline = Deadline(
        TimeDelta::from_std(limits.step_timeout)
            .ok()
            .and_then(|limit| now.checked_add_signed(limit))
            .map_or(run_deadline.0, |end| end.min(run_deadline.0)),
    );
    let mut sent = 0;
    for alias in order {
        if sent >= limits.attempts || deadline.remaining().is_none() {
            break;
        }
        let Some(prepared) = deadline
            .within(limits.step_timeout, port.prepare(alias, deadline))
            .await
        else {
            break;
        };
        let Some(mut candidate) = prepared? else {
            continue;
        };
        if deadline.remaining().is_none() {
            break;
        }
        if !port.reserve(&candidate).await? {
            continue;
        }
        let authorization = deadline
            .within(limits.step_timeout, port.authorize(&candidate))
            .await;
        let Some(remaining) = deadline
            .remaining()
            .filter(|_| matches!(&authorization, Some(Ok(true))))
        else {
            port.settle(
                &candidate,
                Receipt {
                    outcome: Outcome::NotSent,
                    usage: Usage::ZERO,
                },
            )
            .await?;
            if let Some(result) = authorization {
                result?;
            }
            continue;
        };
        sent += 1;
        let response = tokio::time::timeout(
            remaining.min(limits.attempt_timeout),
            port.send(&mut candidate),
        )
        .await
        .ok();
        let receipt = match &response {
            Some(Ok(response)) => Receipt {
                outcome: Outcome::Completed,
                usage: response.usage,
            },
            Some(Err(failure)) => Receipt {
                outcome: Outcome::Failed(failure.reason),
                usage: failure.usage,
            },
            None => Receipt {
                outcome: Outcome::Timeout,
                usage: Usage::default(),
            },
        };
        port.settle(&candidate, receipt).await?;
        if let Some(Ok(response)) = response {
            return Ok(Some(response.decision));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Port {
        events: Mutex<Vec<String>>,
        receipts: Mutex<Vec<(String, Receipt)>>,
    }

    impl ModelPort for Port {
        type Prepared = String;
        type Decision = Option<bool>;
        type Error = &'static str;

        async fn prepare(&self, alias: &str, _: Deadline) -> Result<Option<String>, Self::Error> {
            if alias == "prepare_timeout" {
                return std::future::pending().await;
            }
            Ok((alias != "outside_scope").then(|| alias.to_owned()))
        }

        async fn reserve(&self, candidate: &String) -> Result<bool, Self::Error> {
            Ok(candidate != "already_reserved")
        }

        async fn authorize(&self, candidate: &String) -> Result<bool, Self::Error> {
            if candidate == "authorize_timeout" {
                return std::future::pending().await;
            }
            if candidate == "history_changed" {
                return Err("history changed");
            }
            Ok(candidate != "disabled")
        }

        async fn send(
            &self,
            candidate: &mut String,
        ) -> Result<Response<Self::Decision>, SendFailure> {
            self.events.lock().unwrap().push(candidate.clone());
            match candidate.as_str() {
                "timeout" => std::future::pending().await,
                "limited" => Err(Failure::Throttled(1).into()),
                "rejected" => Err(Failure::Rejected.into()),
                "invalid_output" => Err(SendFailure {
                    reason: Failure::Output,
                    usage: Usage {
                        input: Some(40),
                        output: Some(80),
                    },
                }),
                _ => Ok(Response {
                    decision: None,
                    usage: Usage {
                        input: Some(28),
                        output: None,
                    },
                }),
            }
        }

        async fn settle(&self, candidate: &String, receipt: Receipt) -> Result<(), Self::Error> {
            self.receipts
                .lock()
                .unwrap()
                .push((candidate.clone(), receipt));
            if candidate == "stale_result" {
                return Err("stale result");
            }
            Ok(())
        }
    }

    fn deadline() -> Deadline {
        Deadline(Utc::now() + TimeDelta::seconds(3))
    }

    fn limits(attempts: usize) -> Limits {
        Limits {
            step_timeout: Duration::from_secs(1),
            attempt_timeout: Duration::from_millis(10),
            attempts,
        }
    }

    #[tokio::test]
    async fn ordered_fallback_charges_actual_attempts_and_stops_on_empty_decision() {
        let port = Port::default();
        let route = [
            "outside_scope",
            "already_reserved",
            "disabled",
            "timeout",
            "limited",
            "fallback",
            "later",
        ]
        .map(str::to_owned);
        assert_eq!(
            infer(&route, deadline(), limits(3), &port).await.unwrap(),
            Some(None)
        );
        assert_eq!(
            *port.events.lock().unwrap(),
            ["timeout", "limited", "fallback"]
        );
        let receipts = port.receipts.lock().unwrap();
        assert_eq!(
            receipts[0].1,
            Receipt {
                outcome: Outcome::NotSent,
                usage: Usage::ZERO
            }
        );
        assert_eq!(
            receipts[1].1,
            Receipt {
                outcome: Outcome::Timeout,
                usage: Usage::default()
            }
        );
        assert_eq!(
            receipts[2].1.outcome,
            Outcome::Failed(Failure::Throttled(1))
        );
        assert_eq!(
            receipts[3].1,
            Receipt {
                outcome: Outcome::Completed,
                usage: Usage {
                    input: Some(28),
                    output: None
                }
            }
        );

        let port = Port::default();
        assert_eq!(
            infer(&route, deadline(), limits(1), &port).await.unwrap(),
            None
        );
        assert_eq!(*port.events.lock().unwrap(), ["timeout"]);
    }

    #[tokio::test]
    async fn rejects_changed_context_before_and_after_dispatch() {
        let port = Port::default();
        let route = ["history_changed", "fallback"].map(str::to_owned);
        assert_eq!(
            infer(&route, deadline(), limits(2), &port).await,
            Err("history changed")
        );
        assert!(port.events.lock().unwrap().is_empty());
        assert_eq!(port.receipts.lock().unwrap()[0].1.usage, Usage::ZERO);

        let port = Port::default();
        let route = ["stale_result", "fallback"].map(str::to_owned);
        assert_eq!(
            infer(&route, deadline(), limits(2), &port).await,
            Err("stale result")
        );
        assert_eq!(*port.events.lock().unwrap(), ["stale_result"]);
        assert_eq!(port.receipts.lock().unwrap()[0].1.usage.input, Some(28));
    }

    #[tokio::test]
    async fn a_rejected_request_consumes_an_attempt_and_keeps_unreported_usage_unknown() {
        let route = ["rejected", "fallback"].map(str::to_owned);
        for (budget, expected, sent) in [
            (1, None, &["rejected"][..]),
            (2, Some(None), &["rejected", "fallback"][..]),
        ] {
            let port = Port::default();
            assert_eq!(
                infer(&route, deadline(), limits(budget), &port)
                    .await
                    .unwrap(),
                expected
            );
            assert_eq!(*port.events.lock().unwrap(), sent);
            let receipts = port.receipts.lock().unwrap();
            assert_eq!(receipts.len(), sent.len());
            assert_eq!(receipts[0].0, "rejected");
            assert_eq!(
                receipts[0].1,
                Receipt {
                    outcome: Outcome::Failed(Failure::Rejected),
                    usage: Usage::default(),
                }
            );
            if let Some((target, receipt)) = receipts.get(1) {
                assert_eq!(target, "fallback");
                assert_eq!(receipt.outcome, Outcome::Completed);
            }
        }
    }

    #[tokio::test]
    async fn settles_reported_usage_for_invalid_output_before_using_fallback() {
        let port = Port::default();
        let route = ["invalid_output", "fallback"].map(str::to_owned);
        assert_eq!(
            infer(&route, deadline(), limits(2), &port).await.unwrap(),
            Some(None)
        );
        let receipts = port.receipts.lock().unwrap();
        assert_eq!(receipts[0].0, "invalid_output");
        assert_eq!(
            receipts[0].1,
            Receipt {
                outcome: Outcome::Failed(Failure::Output),
                usage: Usage {
                    input: Some(40),
                    output: Some(80),
                },
            }
        );
        assert_eq!(receipts[1].0, "fallback");
        assert_eq!(receipts[1].1.outcome, Outcome::Completed);
    }

    #[tokio::test]
    async fn shared_deadline_bounds_preparation_and_authorization() {
        for (alias, expected_receipts) in [("prepare_timeout", 0), ("authorize_timeout", 1)] {
            let port = Port::default();
            let route = [alias, "fallback"].map(str::to_owned);
            let limits = Limits {
                step_timeout: Duration::from_millis(30),
                ..limits(2)
            };
            let result = tokio::time::timeout(
                Duration::from_secs(1),
                infer(&route, deadline(), limits, &port),
            )
            .await
            .expect("model preflight must finish at the step deadline");
            assert_eq!(result.unwrap(), None);
            assert!(port.events.lock().unwrap().is_empty());
            let receipts = port.receipts.lock().unwrap();
            assert_eq!(receipts.len(), expected_receipts);
            if let Some((_, receipt)) = receipts.first() {
                assert_eq!(receipt.outcome, Outcome::NotSent);
                assert_eq!(receipt.usage, Usage::ZERO);
            }
        }
    }
}
