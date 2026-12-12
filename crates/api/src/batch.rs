//! Group-commit coordinator (ADR-0022, step 3.03).
//!
//! A small pool of committer tasks collects the posts in flight at the same
//! moment and commits them in single transactions (`post_batch_with_retry`), so
//! the disk flush is paid once per batch and the chain head — the single row
//! every posting locks — is taken once per batch instead of once per entry.
//!
//! Every caller still submits one posting and awaits its own `PostedEntry` or
//! error; a caller cannot tell a batched commit from a solo one except by its
//! latency. `submit` spreads the posts across the committers round-robin, so
//! several batches commit **concurrently** on their own connections and contend
//! on the chain head only for the brief appends at the end of each batch (the
//! appends are deferred there by `post_batch`). That concurrency is the point: a
//! *single* committer measured as a throughput regression, because funnelling
//! every write through one connection forfeits the parallelism the pooled write
//! path and Postgres's own WAL group commit already provide; the group-commit
//! win lives in *concurrent* batchers (see
//! `docs/perf/3.03-group-commit-measurement.md`).
//!
//! Started by `AppState` when `MEZGEB_BATCH_MAX >= 2`, with `MEZGEB_BATCH_COMMITTERS`
//! committers; below 2 the service posts each entry on its own, exactly as
//! before. **Off by default** (`MEZGEB_BATCH_MAX=0`) until the concurrent-committer
//! design is validated on reference hardware.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mezgeb_core::{LedgerError, PostedEntry};
use mezgeb_engine::{PostOptions, PostRequest, post_batch_with_retry};
use sqlx::PgPool;
use sqlx::pool::PoolConnection;
use sqlx::postgres::Postgres;
use tokio::sync::{mpsc, oneshot};

/// How batches are formed: `committers` committers run concurrently, each
/// committing at most `max` postings, or whatever has arrived when `window`
/// elapses after the first of them, whichever comes first.
#[derive(Debug, Clone, Copy)]
pub struct BatchPolicy {
    pub committers: usize,
    pub max: usize,
    pub window: Duration,
}

/// One submitted posting and the channel its result goes back on.
struct Job {
    request: PostRequest,
    reply: oneshot::Sender<Result<PostedEntry, LedgerError>>,
}

/// A handle to the committer pool. Cloning it is cheap (an `Arc` and an atomic),
/// so every request shares one coordinator.
#[derive(Clone)]
pub struct Coordinator {
    txs: Arc<Vec<mpsc::Sender<Job>>>,
    next: Arc<AtomicUsize>,
}

impl Coordinator {
    /// Starts the committer tasks and returns a handle for submitting postings.
    /// Each committer holds one database connection and runs until every handle
    /// is dropped and its queue is drained, so a graceful shutdown that lets
    /// in-flight requests finish also commits their batches before the tasks
    /// exit.
    pub fn start(pool: PgPool, options: PostOptions, policy: BatchPolicy) -> Coordinator {
        let committers = policy.committers.max(1);
        // A few batches of slack per committer, so submitters feel back-pressure
        // (an awaited send) rather than piling up without bound.
        let capacity = policy.max.saturating_mul(8).max(8);
        let mut txs = Vec::with_capacity(committers);
        for _ in 0..committers {
            let (tx, rx) = mpsc::channel(capacity);
            tokio::spawn(committer(
                pool.clone(),
                options.clone(),
                policy.max,
                policy.window,
                rx,
            ));
            txs.push(tx);
        }
        Coordinator {
            txs: Arc::new(txs),
            next: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Submits one posting and awaits its result, as if it had been posted on
    /// its own. The post goes to the next committer round-robin. A stopped
    /// committer surfaces as a storage error, which the caller may retry.
    pub async fn submit(&self, request: PostRequest) -> Result<PostedEntry, LedgerError> {
        let (reply, answer) = oneshot::channel();
        let which = self.next.fetch_add(1, Ordering::Relaxed) % self.txs.len();
        self.txs[which]
            .send(Job { request, reply })
            .await
            .map_err(|_| LedgerError::Storage("the batch committer has stopped".to_owned()))?;
        answer.await.map_err(|_| {
            LedgerError::Storage("the batch committer dropped the request".to_owned())
        })?
    }
}

/// One committer loop: form a batch (one blocking receive, then fill up to the
/// size or the window), commit it, and answer each member in request order.
async fn committer(
    pool: PgPool,
    options: PostOptions,
    max: usize,
    window: Duration,
    mut rx: mpsc::Receiver<Job>,
) {
    // Held across batches; re-acquired only after an error, so the steady state
    // is one dedicated connection per committer.
    let mut held: Option<PoolConnection<Postgres>> = None;
    while let Some(first) = rx.recv().await {
        let mut jobs = vec![first];
        let deadline = tokio::time::Instant::now() + window;
        while jobs.len() < max {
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
