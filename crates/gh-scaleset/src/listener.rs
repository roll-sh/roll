//! Holds a scale set's session and turns its messages into how many runners to have (scaleset's
//! `listener/listener.go`, with the message handling of its `examples/dockerscaleset/scaler.go`; the
//! session conflicts are from actions-runner-controller 0.13's `cmd/ghalistener/listener/listener.go`
//! and the rate limits from its `cmd/ghalistener/main.go`).
//!
//! The Go listener stops at an error and Kubernetes starts another; this one starts over itself.

use crate::types::{JobCompleted, JobStarted, Message, Statistics};
use crate::{Client, Error, Result, Session};
use async_trait::async_trait;
use reqwest::StatusCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// How often a session is asked for while another holds the scale set's.
const CONFLICTS: u32 = 10;
/// What's under way when the listener is stopped, and ending the session, get this long each.
const GRACE: Duration = Duration::from_secs(30);
/// A rate limit: what to wait when GitHub doesn't say, at most, and spread over how long (listeners
/// of one installation all hear the same reset).
const LIMITED: Duration = Duration::from_secs(60);
const LIMITED_MAX: Duration = Duration::from_secs(3600);
const LIMITED_SPREAD: Duration = Duration::from_secs(30);

/// Starts and stops the runners. Called by one listener one call at a time, and nothing is polled
/// meanwhile: hand the work on rather than wait for machines in here.
#[async_trait]
pub trait Handler: Send + Sync {
    /// `assigned` jobs need a runner, those running included. Answers how many runners it wants to
    /// have. Called after every message, and with what was last known when a poll brings none
    /// (about every 50 seconds), so it can put right what drifted.
    async fn desired(&self, assigned: u32, statistics: &Statistics) -> u32;
    /// A runner took a job. A listener says so once, but one started later may say it again, if
    /// this one stopped before GitHub knew.
    async fn started(&self, job: &JobStarted);
    /// A job ended, or was never taken by a runner. Repeats as [`started`](Handler::started) does.
    async fn completed(&self, job: &JobCompleted);
}

pub struct Listener {
    client: Arc<Client>,
    scale_set_id: i64,
    owner: String,
    max_runners: AtomicU32,
}

/// What has been handled, kept across sessions.
#[derive(Default)]
struct Progress {
    statistics: Statistics,
    /// In this session: ids start over in the next, for all GitHub says.
    last: Option<i64>,
    /// Handled, and GitHub hasn't been told yet: it sends it again.
    unacknowledged: Option<Message>,
    wanted: Option<u32>,
}

enum Step {
    Next,
    Stopped,
}

impl Listener {
    /// `owner` names this listener to GitHub; `max_runners` is how many runners there can be.
    pub fn new(
        client: Arc<Client>,
        scale_set_id: i64,
        owner: impl Into<String>,
        max_runners: u32,
    ) -> Self {
        Listener {
            client,
            scale_set_id,
            owner: owner.into(),
            max_runners: AtomicU32::new(max_runners),
        }
    }

    /// Takes effect with the next poll.
    pub fn set_max_runners(&self, max_runners: u32) {
        self.max_runners.store(max_runners, Ordering::Relaxed);
    }

    /// Listen until `stop`: then `Ok`, with the message at hand handled and the session deleted.
    /// Whatever may pass is retried for ever. An error is what won't: the scale set is gone, the
    /// App lost its permission, or another session holds the scale set and doesn't let go.
    ///
    /// Stop it with `stop`. Dropping the future leaves the session open at GitHub, in the way of
    /// the next listener.
    pub async fn run(&self, handler: &dyn Handler, stop: &CancellationToken) -> Result<()> {
        let mut progress = Progress::default();
        let mut failures = 0;
        loop {
            let error = match self.open(stop).await {
                Ok(None) => return Ok(()),
                Ok(Some(session)) => {
                    failures = 0;
                    let (ended, worked) = self.listen(&session, handler, stop, &mut progress).await;
                    match timeout(GRACE, session.delete()).await {
                        Ok(Ok(())) => info!(scale_set = self.scale_set_id, "session ended"),
                        Ok(Err(error)) => {
                            warn!(scale_set = self.scale_set_id, %error, "the session is left to expire")
                        }
                        Err(_) => warn!(
                            scale_set = self.scale_set_id,
                            "the session is left to expire: GitHub doesn't answer"
                        ),
                    }
                    match ended {
                        Ok(()) => return Ok(()),
                        // A session GitHub dropped is replaced; one that never worked won't work next time.
                        Err(error) if !worked => return Err(error),
                        Err(error) => error,
                    }
                }
                Err(error) if !error.is_transient() => return Err(error),
                Err(error) => error,
            };
            warn!(scale_set = self.scale_set_id, %error, failures, "opening another session");
            if !pause(stop, self.wait(&error, failures)).await {
                return Ok(());
            }
            failures += 1;
        }
    }

    /// A new session, waiting while another holds the scale set's; `None` once stopped.
    async fn open(&self, stop: &CancellationToken) -> Result<Option<Session>> {
        for conflicts in 1.. {
            if stop.is_cancelled() {
                return Ok(None);
            }
            // Not dropped at a stop: GitHub may have opened it already, and then it's to be deleted.
            match finish(
                stop,
                Session::create(self.client.clone(), self.scale_set_id, &self.owner),
            )
            .await
            {
                None => return Ok(None),
                Some(Err(error))
                    if error.status() == Some(StatusCode::CONFLICT) && conflicts < CONFLICTS =>
                {
                    info!(
                        scale_set = self.scale_set_id,
                        conflicts, "another session holds the scale set"
                    );
                }
                Some(session) => return session.map(Some),
            }
            if !pause(stop, self.client.transport.timing.session_conflict).await {
                break;
            }
        }
        Ok(None)
    }

    /// Poll until stopped or until the session is no use any more; and whether a poll ever worked.
    async fn listen(
        &self,
        session: &Session,
        handler: &dyn Handler,
        stop: &CancellationToken,
        progress: &mut Progress,
    ) -> (Result<()>, bool) {
        progress.statistics = session.statistics().await;
        progress.last = None;
        info!(
            scale_set = self.scale_set_id,
            assigned = progress.statistics.total_assigned_jobs,
            "listening for jobs"
        );
        self.report(handler, progress).await;
        let (mut failures, mut worked) = (0, false);
        loop {
            match self.step(session, handler, stop, progress).await {
                Ok(Step::Next) => (failures, worked) = (0, true),
                Ok(Step::Stopped) => return (Ok(()), worked),
                Err(error) if error.is_transient() => {
                    warn!(scale_set = self.scale_set_id, %error, failures, "polling again");
                    if !pause(stop, self.wait(&error, failures)).await {
                        return (Ok(()), worked);
                    }
                    failures += 1;
                }
                Err(error) => return (Err(error), worked),
            }
        }
    }

    /// One message: poll, acquire, handle, acknowledge.
    async fn step(
        &self,
        session: &Session,
        handler: &dyn Handler,
        stop: &CancellationToken,
        progress: &mut Progress,
    ) -> Result<Step> {
        if progress.last.is_some() {
            self.acknowledge(session, stop, progress).await?;
        }
        let poll = session.next_message(progress.last, self.max_runners.load(Ordering::Relaxed));
        let Some(polled) = stop.run_until_cancelled(poll).await else {
            return Ok(Step::Stopped);
        };
        let Some(message) = polled? else {
            self.report(handler, progress).await;
            return Ok(Step::Next);
        };
        let repeated = progress.last.is_some_and(|last| message.id <= last)
            || progress
                .unacknowledged
                .as_ref()
                .is_some_and(|m| m.same_events(&message));
        if !repeated {
            // First, so that nothing is handled twice when it fails and the message comes again.
            if !message.available.is_empty() {
                let ids: Vec<i64> = message
                    .available
                    .iter()
                    .map(|job| job.runner_request_id)
                    .collect();
                let Some(acquired) = stop.run_until_cancelled(session.acquire_jobs(&ids)).await
                else {
                    return Ok(Step::Stopped);
                };
                info!(
                    scale_set = self.scale_set_id,
                    available = ids.len(),
                    acquired = acquired?.len(),
                    "acquired jobs"
                );
            }
            for job in &message.started {
                handler.started(job).await;
            }
            for job in &message.completed {
                handler.completed(job).await;
            }
        }
        progress.statistics = message.statistics.unwrap_or(progress.statistics);
        progress.last = progress.last.max(Some(message.id));
        progress.unacknowledged = Some(message);
        self.report(handler, progress).await;
        self.acknowledge(session, stop, progress).await?;
        Ok(Step::Next)
    }

    async fn report(&self, handler: &dyn Handler, progress: &mut Progress) {
        let assigned = progress.statistics.total_assigned_jobs;
        let wanted = handler.desired(assigned, &progress.statistics).await;
        if progress.wanted.replace(wanted) != Some(wanted) {
            info!(
                scale_set = self.scale_set_id,
                assigned, wanted, "runners wanted"
            );
        }
    }

    async fn acknowledge(
        &self,
        session: &Session,
        stop: &CancellationToken,
        progress: &mut Progress,
    ) -> Result<()> {
        if let Some(message) = &progress.unacknowledged
            && let Some(deleted) = finish(stop, session.delete_message(message.id)).await
        {
            deleted?;
            progress.unacknowledged = None;
        }
        Ok(())
    }

    fn wait(&self, error: &Error, failures: u32) -> Duration {
        match error {
            Error::RateLimited { retry_after, .. } => {
                retry_after.unwrap_or(LIMITED).min(LIMITED_MAX)
                    + LIMITED_SPREAD.mul_f64(rand::random())
            }
            _ => self.client.transport.timing.backoff(failures),
        }
    }
}

impl Message {
    /// The same message sent again: its statistics are newer, its jobs aren't.
    fn same_events(&self, other: &Message) -> bool {
        self.id == other.id
            && self.available == other.available
            && self.started == other.started
            && self.completed == other.completed
    }
}

/// `false` once stopped.
async fn pause(stop: &CancellationToken, wait: Duration) -> bool {
    stop.run_until_cancelled(sleep(wait)).await.is_some()
}

/// Let `work` finish though stopped, but then only for [`GRACE`] more.
async fn finish<T>(stop: &CancellationToken, work: impl Future<Output = T>) -> Option<T> {
    let expired = async {
        stop.cancelled().await;
        sleep(GRACE).await;
    };
    tokio::select! {
        done = work => Some(done),
        () = expired => None,
    }
}
