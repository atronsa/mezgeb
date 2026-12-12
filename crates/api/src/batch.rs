//! Group-commit coordinator (ADR-0022, step 3.03).
//!
//! One committer task collects the posts that are in flight at the same moment
//! and commits them in a single transaction (`post_batch_with_retry`), so the
//! chain head — the single row every posting serialises on — is locked once and
//! the disk flush paid once for the whole batch.
//!
//! Every caller still submits one posting and awaits its own `PostedEntry` or
//! error; a caller cannot tell a batched commit from a solo one except by its
//! latency. Because one task is the only writer, batches never contend on the
//! chain head between themselves, so the batch size and a short fill window are
//! the only throughput/latency knobs (see `docs/perf/3.03-group-commit-measurement.md`).
//!
//! The committer is started by `AppState` when `MEZGEB_BATCH_MAX >= 2`; below
//! that the service posts each entry on its own, exactly as before.
//!
//! **Off by default.** A single committer measured as a *throughput regression*
//! under concurrent load: funnelling every write through one connection forfeits
//! the parallelism the pooled write path and Postgres's own WAL group commit
//! already provide (see `docs/perf/3.03-group-commit-measurement.md`). The win
//! measured for group commit came from *concurrent* batchers, so the planned
//! replacement is a small pool of committers, each batching, that contend only
//! briefly on the chain-head append. Until that lands, the default is off.

use std::time::Duration;

use mezgeb_core::{LedgerError, PostedEntry};
use mezgeb_engine::{PostOptions, PostRequest, post_batch_with_retry};
use sqlx::PgPool;
use sqlx::pool::PoolConnection;
use sqlx::postgres::Postgres;
use tokio::sync::{mpsc, oneshot};

/// How a batch is formed: at most `max` postings, or whatever has arrived when
/// `window` elapses after the first of them, whichever comes first.
#[derive(Debug, Clone, Copy)]
pub struct BatchPolicy {
    pub max: usize,
    pub window: Duration,
}

/// One submitted posting and the channel its result goes back on.
struct Job {
    request: PostRequest,
    reply: oneshot::Sender<Result<PostedEntry, LedgerError>>,
}

/// A handle to the committer task. Cloning it is cheap (an `mpsc` sender), so
/// every request shares one committer.
#[derive(Clone)]
pub struct Coordinator {
    tx: mpsc::Sender<Job>,
}

impl Coordinator {
    /// Starts the committer task and returns a handle for submitting postings.
    /// The task runs until every handle is dropped and the queue is drained, so
    /// a graceful shutdown that lets in-flight requests finish also commits
    /// their batch before the task exits.
    pub fn start(pool: PgPool, options: PostOptions, policy: BatchPolicy) -> Coordinator {
        // A few batches of slack, so submitters feel back-pressure (an awaited
        // send) rather than piling up without bound when the committer is the
        // bottleneck.
        let (tx, rx) = mpsc::channel(policy.max.saturating_mul(8).max(8));
        tokio::spawn(committer(pool, options, policy, rx));
        Coordinator { tx }
    }

    /// Submits one posting and awaits its result, as if it had been posted on
    /// its own. A stopped committer surfaces as a storage error, which the
    /// caller may retry.
    pub async fn submit(&self, request: PostRequest) -> Result<PostedEntry, LedgerError> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Job { request, reply })
            .await
            .map_err(|_| LedgerError::Storage("the batch committer has stopped".to_owned()))?;
        answer.await.map_err(|_| {
            LedgerError::Storage("the batch committer dropped the request".to_owned())
        })?
    }
}

/// The committer loop: form a batch (one blocking receive, then fill up to the
/// size or the window), commit it, and answer each member in request order.
async fn committer(
    pool: PgPool,
    options: PostOptions,
    policy: BatchPolicy,
    mut rx: mpsc::Receiver<Job>,
) {
    // Held across batches; re-acquired only after an error, so the steady state
    // is one dedicated connection for the single writer.
    let mut held: Option<PoolConnection<Postgres>> = None;
    while let Some(first) = rx.recv().await {
        let mut jobs = vec![first];
        let deadline = tokio::time::Instant::now() + policy.window;
        while jobs.len() < policy.max {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(job)) => jobs.push(job),
                // The window elapsed, or every sender is gone: commit what we
                // have. A closed channel ends the outer loop next.
                Ok(None) | Err(_) => break,
            }
        }

        let mut conn = match held.take() {
            Some(conn) => conn,
            None => match pool.acquire().await {
                Ok(conn) => conn,
                Err(error) => {
                    let error = LedgerError::Storage(format!(
                        "batch committer cannot reach the database: {error}"
                    ));
                    for job in jobs {
                        let _ = job.reply.send(Err(error.clone()));
                    }
                    continue;
                }
            },
        };

        let requests: Vec<PostRequest> = jobs.iter().map(|job| job.request.clone()).collect();
        tracing::debug!(batch = requests.len(), "committing a group");
        match post_batch_with_retry(&mut conn, &requests, &options).await {
            Ok(results) => {
                for (job, result) in jobs.into_iter().zip(results) {
                    let _ = job.reply.send(result);
                }
                held = Some(conn); // healthy: keep it for the next batch
            }
            Err(error) => {
                for job in jobs {
                    let _ = job.reply.send(Err(error.clone()));
                }
                // `conn` is dropped: a whole-batch failure may have left it unhealthy.
            }
        }
    }
}
