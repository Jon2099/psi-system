//! Drives an admitted turn from a saved or newly prepared plan to delivery.

use std::ops::ControlFlow;

pub trait RunPort: Sync {
    type Plan: Send;
    type Output: Send;
    type Error: Send;

    /// Load the saved plan or prepare and persist it before returning.
    fn plan(&self) -> impl Future<Output = Result<Self::Plan, Self::Error>> + Send;
    fn resolve(
        &self,
        plan: Self::Plan,
    ) -> impl Future<Output = Result<ControlFlow<Self::Output, Self::Plan>, Self::Error>> + Send;
    fn execute(
        &self,
        plan: Self::Plan,
    ) -> impl Future<Output = Result<Self::Output, Self::Error>> + Send;
    /// Review the result under current policy and commit it with the host's execution rights.
    /// If policy changes during an awaited step, discard output derived under the
    /// earlier revision and reproject from the original result. Reject the commit
    /// if the reviewed revision becomes stale before writing the terminal result.
    fn deliver(&self, output: Self::Output)
    -> impl Future<Output = Result<(), Self::Error>> + Send;
}

pub async fn execute<P: RunPort>(port: &P) -> Result<(), P::Error> {
    let plan = port.plan().await?;
    let output = match port.resolve(plan).await? {
        ControlFlow::Break(output) => output,
        ControlFlow::Continue(plan) => port.execute(plan).await?,
    };
    port.deliver(output).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Port {
        clarify: bool,
        fail_at: Option<&'static str>,
        steps: Mutex<Vec<&'static str>>,
    }

    impl Port {
        fn record(&self, step: &'static str) -> Result<(), &'static str> {
            self.steps.lock().unwrap().push(step);
            if self.fail_at == Some(step) {
                return Err(step);
            }
            Ok(())
        }
    }

    impl RunPort for Port {
        type Plan = ();
        type Output = &'static str;
        type Error = &'static str;

        async fn plan(&self) -> Result<(), Self::Error> {
            self.record("plan")
        }

        async fn resolve(&self, _: ()) -> Result<ControlFlow<Self::Output>, Self::Error> {
            self.record("resolve")?;
            if self.clarify {
                Ok(ControlFlow::Break("clarify"))
            } else {
                Ok(ControlFlow::Continue(()))
            }
        }

        async fn execute(&self, _: ()) -> Result<Self::Output, Self::Error> {
            self.record("execute")?;
            Ok("answer")
        }

        async fn deliver(&self, result: Self::Output) -> Result<(), Self::Error> {
            self.record(result)
        }
    }

    #[tokio::test]
    async fn clarification_skips_execution_and_both_paths_deliver() {
        for (clarify, expected) in [
            (true, &["plan", "resolve", "clarify"][..]),
            (false, &["plan", "resolve", "execute", "answer"][..]),
        ] {
            let port = Port {
                clarify,
                fail_at: None,
                steps: Mutex::new(vec![]),
            };
            execute(&port).await.unwrap();
            assert_eq!(*port.steps.lock().unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn returns_the_stage_error_without_running_later_stages() {
        for (clarify, error, expected) in [
            (false, "plan", &["plan"][..]),
            (false, "resolve", &["plan", "resolve"][..]),
            (false, "execute", &["plan", "resolve", "execute"][..]),
            (
                false,
                "answer",
                &["plan", "resolve", "execute", "answer"][..],
            ),
            (true, "clarify", &["plan", "resolve", "clarify"][..]),
        ] {
            let port = Port {
                clarify,
                fail_at: Some(error),
                steps: Mutex::new(vec![]),
            };
            assert_eq!(execute(&port).await, Err(error));
            assert_eq!(*port.steps.lock().unwrap(), expected);
        }
    }
}
