//! Local operation scheduling shared by the Host, CLI and provisioning.

use std::{
    future::pending,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use futures::FutureExt;
use serde::{Serialize, Serializer, ser::SerializeStruct};
use serde_json::json;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

use super::HostReply;
use crate::model::{self, Error, ErrorCode, PublicError};

#[derive(Clone, Copy, Debug, Default, clap::Args)]
pub struct BatchOptions {
    /// Maximum operations in flight. Defaults to 1 for changes and 8 for reads.
    #[arg(long)]
    pub concurrency: Option<usize>,
    /// Stop dispatching after a failure. Defaults to true for changes and false for reads.
    #[arg(long)]
    pub stop_on_error: Option<bool>,
    /// Limit the whole batch in seconds, including queue time. Zero prevents dispatch.
    #[arg(id = "batch_timeout", long = "batch-timeout", value_name = "SECONDS", value_parser = batch_timeout)]
    pub timeout: Option<Duration>,
}

fn batch_timeout(value: &str) -> Result<Duration> {
    Ok(Duration::try_from_secs_f64(value.parse()?)?)
}

impl BatchOptions {
    pub fn resolve(self, mutating: bool) -> model::Result<(usize, bool)> {
        let concurrency = self.concurrency.unwrap_or(if mutating { 1 } else { 8 });
        if concurrency == 0 {
            return Err(Error::invalid(
                "concurrency",
                "concurrency must be positive",
            ));
        }
        if self
            .timeout
            .is_some_and(|d| Instant::now().checked_add(d).is_none())
        {
            return Err(Error::invalid("timeout", "batch timeout is out of range"));
        }
        Ok((concurrency, self.stop_on_error.unwrap_or(mutating)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeState {
    Done,
    Failed,
    Unknown,
    NotStarted,
}

#[derive(Debug, Serialize)]
pub struct RoomOutcome<T = HostReply> {
    pub number: u16,
    pub state: OutcomeState,
    /// Only a host receipt or a confirmed result establishes acceptance.
    pub submitted: Option<bool>,
    #[serde(serialize_with = "serialize_result", bound(serialize = "T: Serialize"))]
    pub result: model::Result<T>,
}

impl<T> RoomOutcome<T> {
    pub(crate) fn from_result(number: u16, result: model::Result<T>) -> Self {
        let (state, submitted) = match &result {
            Ok(_) => (OutcomeState::Done, Some(true)),
            Err(error) if error.code == ErrorCode::Unknown => {
                (OutcomeState::Unknown, error.submitted())
            }
            Err(error) => (OutcomeState::Failed, error.submitted()),
        };
        Self {
            number,
            state,
            submitted,
            result,
        }
    }

    pub(crate) fn and_then<U>(self, decode: impl FnOnce(T) -> model::Result<U>) -> RoomOutcome<U> {
        let result = self.result.and_then(decode);
        let state = if self.state == OutcomeState::Done && result.is_err() {
            OutcomeState::Failed
        } else {
            self.state
        };
        RoomOutcome {
            number: self.number,
            state,
            submitted: self.submitted,
            result,
        }
    }

    pub(crate) fn interrupted(number: u16, submitted: Option<bool>, reason: Interruption) -> Self {
        let state = if submitted == Some(false) {
            OutcomeState::NotStarted
        } else {
            OutcomeState::Unknown
        };
        let (code, message) = match reason {
            Interruption::Timeout => (ErrorCode::Timeout, "batch deadline exceeded"),
            Interruption::Cancelled => (ErrorCode::Unknown, "batch cancelled"),
            Interruption::Stopped => (
                ErrorCode::NotReady,
                "batch stopped after an earlier failure",
            ),
        };
        let error = Error::new(code, message).with_public(PublicError {
            number: Some(number),
            submitted,
            ..Default::default()
        });
        Self {
            number,
            state,
            submitted,
            result: Err(error),
        }
    }
}

pub(crate) fn serialize_result<T: Serialize, S: Serializer>(
    result: &model::Result<T>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut row = serializer.serialize_struct("Result", 2)?;
    row.serialize_field("ok", &result.is_ok())?;
    match result {
        Ok(value) => row.serialize_field("value", value)?,
        Err(error) if error.code == ErrorCode::Invalid && error.context.is_empty() => {
            row.serialize_field("error", &json!({"code":error.code,"message":error.message}))?;
        }
        Err(error) => row.serialize_field("error", error)?,
    }
    row.end()
}

#[derive(Clone, Copy)]
pub(crate) enum Interruption {
    Timeout,
    Cancelled,
    Stopped,
}

pub(crate) struct Batch {
    concurrency: usize,
    stop_on_error: bool,
    deadline: Option<Instant>,
}

impl Batch {
    pub(crate) fn new(
        start: Instant,
        options: BatchOptions,
        mutating: bool,
    ) -> model::Result<Self> {
        let (concurrency, stop_on_error) = options.resolve(mutating)?;
        Ok(Self {
            concurrency,
            stop_on_error,
            deadline: options.timeout.map(|timeout| start + timeout),
        })
    }

    pub(crate) async fn expired(&self) {
        match self.deadline {
            Some(at) => sleep_until(at).await,
            None => pending().await,
        }
    }

    /// Inputs become ready when the caller has acquired any required room locks.
    pub(crate) async fn run<I, T, F: Future<Output = model::Result<T>>>(
        &self,
        inputs: impl Iterator<Item = (u16, impl Future<Output = I>)>,
        cancel: impl Future<Output = ()>,
        finish_accepted: bool,
        job: impl Fn(I, Arc<AtomicBool>) -> F,
    ) -> Vec<RoomOutcome<T>> {
        let interrupt = async {
            tokio::select! {
                biased;
                _ = cancel => Interruption::Cancelled,
                _ = self.expired() => Interruption::Timeout,
            }
        }
        .shared();
        let stopped = CancellationToken::new();
        let tasks = inputs.map(|(number, input)| {
            let (job, stopped, interrupt) = (&job, &stopped, interrupt.clone());
            async move {
                let skipped = |reason| RoomOutcome::interrupted(number, Some(false), reason);
                let input = tokio::select! {
                    biased;
                    reason = interrupt.clone() => return skipped(reason),
                    _ = stopped.cancelled() => return skipped(Interruption::Stopped),
                    value = input => value,
                };
                if self.deadline.is_some_and(|at| at <= Instant::now()) {
                    return skipped(Interruption::Timeout);
                }
                let accepted = Arc::new(AtomicBool::default());
                let mut task = std::pin::pin!(job(input, accepted.clone()));
                let result = tokio::select! {
                    biased;
                    result = &mut task => result,
                    reason = interrupt => {
                        let submitted = accepted.load(Ordering::Acquire);
                        if !finish_accepted || !submitted {
                            return RoomOutcome::interrupted(number, submitted.then_some(true), reason);
                        }
                        // A local edit that has reached disk must finish its reload.
                        task.await
                    }
                };
                if self.stop_on_error && result.is_err() {
                    stopped.cancel();
                }
                let mut row = RoomOutcome::from_result(number, result);
                if accepted.load(Ordering::Acquire) {
                    row.submitted = Some(true);
                }
                row
            }
        });
        crate::batch::collect(tasks, self.concurrency).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::ready, sync::atomic::AtomicUsize};

    #[tokio::test]
    async fn cancellation_on_completion_stops_the_next_dispatch() {
        let cancel = tokio::sync::Notify::new();
        let batch = Batch::new(Instant::now(), BatchOptions::default(), true).unwrap();
        let inputs = (7..=9).map(|n| (n, ready(n)));
        let rows = batch
            .run(inputs, cancel.notified(), false, |n, _| {
                assert_eq!(n, 7, "dispatched a room after cancellation");
                cancel.notify_one();
                ready(Ok(n))
            })
            .await;
        assert_eq!(rows[0].result, Ok(7));
        assert!(
            rows[1..]
                .iter()
                .all(|row| row.state == OutcomeState::NotStarted)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_keeps_completed_work_and_distinguishes_acceptance_from_dispatch() {
        let options = BatchOptions {
            timeout: Some(Duration::from_secs(1)),
            ..Default::default()
        };
        let started = AtomicUsize::default();
        let start = Instant::now();
        tokio::time::advance(Duration::from_millis(500)).await;
        let batch = Batch::new(start, options, false).unwrap();
        let inputs = (0..121).map(|n| (n, ready(n)));
        let rows = batch
            .run(inputs, pending(), false, |number, accepted| {
                started.fetch_add(1, Ordering::Relaxed);
                async move {
                    if number == 0 {
                        return Ok(());
                    }
                    if number == 1 {
                        accepted.store(true, Ordering::Relaxed);
                    }
                    pending().await
                }
            })
            .await;
        assert!(start.elapsed() < Duration::from_millis(1500));
        assert_eq!(started.into_inner(), 9);
        assert_eq!(rows[0].state, OutcomeState::Done);
        assert_eq!(
            (rows[1].state, rows[1].submitted),
            (OutcomeState::Unknown, Some(true))
        );
        assert!(
            rows[2..9]
                .iter()
                .all(|r| r.state == OutcomeState::Unknown && r.submitted.is_none())
        );
        assert!(
            rows[9..]
                .iter()
                .all(|r| r.state == OutcomeState::NotStarted && r.submitted == Some(false))
        );
    }
}
