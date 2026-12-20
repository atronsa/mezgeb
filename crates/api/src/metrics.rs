//! The `/metrics` endpoint and its in-process registry (step 3.09, [ADR-0031]).
//!
//! We render the Prometheus text exposition format ourselves — no metrics
//! library. Two kinds of number meet here:
//!
//! - **Technical** metrics are counters and a histogram the request path feeds
//!   as traffic flows: request rate and duration (RED), postings by template,
//!   the database pool's utilisation, and the engine's posting retries.
//! - **Financial** metrics are the ledger's point-in-time truth, read by SQL at
//!   scrape time through a **read-only** connection (least privilege, since it
//!   reads the verifier's and checkpoint tables): suspense, escrow, clearing
//!   ageing, open disputes, the last verification and the newest checkpoint.
//!
//! Labels are bounded by construction: method, a `2xx`/`4xx`/`5xx` status class,
//! a template name from the closed released set, a currency, an account code, a
//! dispute reason — never an id or a path. `/metrics` needs no authentication
//! and is meant to be reached only from the monitoring network.
//!
//! [ADR-0031]: ../../docs/adr/0031-observability-pull-based-prometheus.md

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use mezgeb_core::Timestamp;
use mezgeb_engine::{RetryStats, financial_metrics};
use mezgeb_ops::AGED_ACCOUNTS;
use sqlx::PgPool;

use crate::AppState;

/// Request-duration histogram buckets, in seconds (Prometheus convention). The
/// `+Inf` bucket is the total count and is implicit.
const BUCKETS_SECONDS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// The in-process technical registry, held in [`AppState`] behind an `Arc`.
pub struct Metrics {
    /// Request count by (method, status class).
    requests: Mutex<BTreeMap<(String, &'static str), u64>>,
    /// Non-cumulative per-bucket request-duration counts (len = buckets).
    duration_buckets: Vec<AtomicU64>,
    duration_sum_micros: AtomicU64,
    duration_count: AtomicU64,
    /// Postings booked through the operations route, by template name.
    postings: Mutex<BTreeMap<String, u64>>,
    /// Last time each periodic worker made progress (Unix seconds), for the
    /// stalled-worker alert.
    worker_progress: Mutex<BTreeMap<String, i64>>,
}

impl Default for Metrics {
    fn default() -> Self {
        Metrics {
            requests: Mutex::new(BTreeMap::new()),
            duration_buckets: (0..BUCKETS_SECONDS.len())
                .map(|_| AtomicU64::new(0))
                .collect(),
            duration_sum_micros: AtomicU64::new(0),
            duration_count: AtomicU64::new(0),
            postings: Mutex::new(BTreeMap::new()),
            worker_progress: Mutex::new(BTreeMap::new()),
        }
    }
}

impl Metrics {
    pub fn new() -> Metrics {
        Metrics::default()
    }

    /// Record one finished request: its method, status and how long it took.
    pub fn observe_request(&self, method: &str, status: u16, elapsed: Duration) {
        if let Ok(mut requests) = self.requests.lock() {
            *requests
                .entry((method.to_owned(), status_class(status)))
                .or_insert(0) += 1;
        }
        let secs = elapsed.as_secs_f64();
        if let Some(idx) = BUCKETS_SECONDS.iter().position(|b| secs <= *b) {
            self.duration_buckets[idx].fetch_add(1, Ordering::Relaxed);
        }
        // Over the largest bucket: counted only in the total (the +Inf bucket).
        self.duration_sum_micros
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
        self.duration_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one entry booked through a template (the operations route).
    pub fn record_posting(&self, template: &str) {
        if let Ok(mut postings) = self.postings.lock() {
            *postings.entry(template.to_owned()).or_insert(0) += 1;
        }
    }

    /// Record that a periodic worker just made progress. The stalled-worker
    /// alert fires when `time()` outruns this by more than the agreed bound.
    pub fn record_worker_progress(&self, worker: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        if let Ok(mut progress) = self.worker_progress.lock() {
            progress.insert(worker.to_owned(), now);
        }
    }

    /// Render the technical metrics as Prometheus text.
    fn render(&self, out: &mut String) {
        out.push_str("# HELP mezgeb_http_requests_total Requests by method and status class.\n");
        out.push_str("# TYPE mezgeb_http_requests_total counter\n");
        if let Ok(requests) = self.requests.lock() {
            for ((method, class), count) in requests.iter() {
                let _ = writeln!(
                    out,
                    "mezgeb_http_requests_total{{method=\"{}\",status=\"{class}\"}} {count}",
                    escape(method)
                );
            }
        }

        out.push_str("# HELP mezgeb_http_request_duration_seconds Request duration in seconds.\n");
        out.push_str("# TYPE mezgeb_http_request_duration_seconds histogram\n");
        let mut cumulative = 0u64;
        for (idx, bound) in BUCKETS_SECONDS.iter().enumerate() {
            cumulative += self.duration_buckets[idx].load(Ordering::Relaxed);
            let _ = writeln!(
                out,
                "mezgeb_http_request_duration_seconds_bucket{{le=\"{bound}\"}} {cumulative}"
            );
        }
        let count = self.duration_count.load(Ordering::Relaxed);
        let sum_seconds = self.duration_sum_micros.load(Ordering::Relaxed) as f64 / 1_000_000.0;
        let _ = writeln!(
            out,
            "mezgeb_http_request_duration_seconds_bucket{{le=\"+Inf\"}} {count}"
        );
        let _ = writeln!(
            out,
            "mezgeb_http_request_duration_seconds_sum {sum_seconds}"
        );
        let _ = writeln!(out, "mezgeb_http_request_duration_seconds_count {count}");

        out.push_str(
            "# HELP mezgeb_postings_total Entries booked by template (operations route).\n",
        );
        out.push_str("# TYPE mezgeb_postings_total counter\n");
        if let Ok(postings) = self.postings.lock() {
            for (template, count) in postings.iter() {
                let _ = writeln!(
                    out,
                    "mezgeb_postings_total{{template=\"{}\"}} {count}",
                    escape(template)
                );
            }
        }

        out.push_str(
            "# HELP mezgeb_worker_last_progress_timestamp_seconds Unix time a worker last made progress.\n",
        );
        out.push_str("# TYPE mezgeb_worker_last_progress_timestamp_seconds gauge\n");
        if let Ok(progress) = self.worker_progress.lock() {
            for (worker, at) in progress.iter() {
                let _ = writeln!(
                    out,
                    "mezgeb_worker_last_progress_timestamp_seconds{{worker=\"{}\"}} {at}",
                    escape(worker)
                );
            }
        }
    }
}

/// `2xx`, `4xx`, `5xx`, `3xx`, `1xx`, or `other` — a bounded status class.
fn status_class(status: u16) -> &'static str {
    match status {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        500..=599 => "5xx",
        _ => "other",
    }
}

/// Escape a Prometheus label value (backslash, double-quote, newline).
fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn now() -> Timestamp {
    let micros = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0);
    Timestamp::from_micros(micros)
}

/// Pool utilisation, for the USE picture.
fn render_pool(out: &mut String, pool: &PgPool) {
    let size = u64::from(pool.size());
    let idle = pool.num_idle() as u64;
    let in_use = size.saturating_sub(idle);
    out.push_str("# HELP mezgeb_db_pool_connections Database pool connections by state.\n");
    out.push_str("# TYPE mezgeb_db_pool_connections gauge\n");
    let _ = writeln!(
        out,
        "mezgeb_db_pool_connections{{state=\"in_use\"}} {in_use}"
    );
    let _ = writeln!(out, "mezgeb_db_pool_connections{{state=\"idle\"}} {idle}");
}

/// Engine posting contention, from the shared [`RetryStats`].
fn render_retries(out: &mut String, stats: &RetryStats) {
    out.push_str(
        "# HELP mezgeb_post_attempts_total Posting transactions started, retries included.\n",
    );
    out.push_str("# TYPE mezgeb_post_attempts_total counter\n");
    let _ = writeln!(out, "mezgeb_post_attempts_total {}", stats.attempts());
    out.push_str("# HELP mezgeb_post_retries_total Posting retries after a conflict, by kind.\n");
    out.push_str("# TYPE mezgeb_post_retries_total counter\n");
    let _ = writeln!(
        out,
        "mezgeb_post_retries_total{{kind=\"deadlock\"}} {}",
        stats.deadlock_retries()
    );
    let _ = writeln!(
        out,
        "mezgeb_post_retries_total{{kind=\"serialization\"}} {}",
        stats.serialization_retries()
    );
    out.push_str(
        "# HELP mezgeb_post_gave_up_total Postings that still conflicted after the last attempt.\n",
    );
    out.push_str("# TYPE mezgeb_post_gave_up_total counter\n");
    let _ = writeln!(out, "mezgeb_post_gave_up_total {}", stats.gave_up());
}

/// The financial metrics, read from the ledger at scrape time.
async fn render_financial(out: &mut String, pool: &PgPool, when: Timestamp) {
    let mut conn = match pool.acquire().await {
        Ok(conn) => conn,
        Err(cause) => {
            tracing::error!(%cause, "metrics: cannot acquire the read-only connection");
            return;
        }
    };
    let metrics = match financial_metrics(&mut conn, AGED_ACCOUNTS, when).await {
        Ok(metrics) => metrics,
        Err(cause) => {
            tracing::error!(%cause, "metrics: the financial scrape failed");
            return;
        }
    };

    out.push_str(
        "# HELP mezgeb_suspense_balance_minor Net suspense balance (9010, 9040), minor units.\n",
    );
    out.push_str("# TYPE mezgeb_suspense_balance_minor gauge\n");
    for b in &metrics.suspense {
        let _ = writeln!(
            out,
            "mezgeb_suspense_balance_minor{{currency=\"{}\"}} {}",
            escape(&b.currency),
            b.minor
        );
    }

    out.push_str(
        "# HELP mezgeb_escrow_exposure_minor Outstanding offline escrow (2050), minor units.\n",
    );
    out.push_str("# TYPE mezgeb_escrow_exposure_minor gauge\n");
    for b in &metrics.escrow {
        let _ = writeln!(
            out,
            "mezgeb_escrow_exposure_minor{{currency=\"{}\"}} {}",
            escape(&b.currency),
            b.minor
        );
    }

    out.push_str("# HELP mezgeb_clearing_open_items Open items under each aged account code.\n");
    out.push_str("# TYPE mezgeb_clearing_open_items gauge\n");
    for c in &metrics.clearing {
        let _ = writeln!(
            out,
            "mezgeb_clearing_open_items{{code=\"{}\"}} {}",
            c.code, c.open_items
        );
    }
    out.push_str(
        "# HELP mezgeb_clearing_oldest_age_seconds Age of the oldest open item per code.\n",
    );
    out.push_str("# TYPE mezgeb_clearing_oldest_age_seconds gauge\n");
    for c in &metrics.clearing {
        let _ = writeln!(
            out,
            "mezgeb_clearing_oldest_age_seconds{{code=\"{}\"}} {}",
            c.code, c.oldest_age_seconds
        );
    }

    out.push_str("# HELP mezgeb_offline_disputes_open Open offline disputes by reason.\n");
    out.push_str("# TYPE mezgeb_offline_disputes_open gauge\n");
    for d in &metrics.open_disputes {
        let _ = writeln!(
            out,
            "mezgeb_offline_disputes_open{{reason=\"{}\"}} {}",
            escape(&d.reason),
            d.open
        );
    }

    if let Some(verify) = metrics.verify {
        out.push_str(
            "# HELP mezgeb_verify_last_clean 1 if the last verification run was clean, else 0.\n",
        );
        out.push_str("# TYPE mezgeb_verify_last_clean gauge\n");
        let _ = writeln!(out, "mezgeb_verify_last_clean {}", u8::from(verify.clean));
        out.push_str(
            "# HELP mezgeb_verify_last_run_age_seconds Age of the last verification run.\n",
        );
        out.push_str("# TYPE mezgeb_verify_last_run_age_seconds gauge\n");
        let _ = writeln!(
            out,
            "mezgeb_verify_last_run_age_seconds {}",
            verify.age_seconds
        );
    }

    if let Some(age) = metrics.checkpoint_age_seconds {
        out.push_str("# HELP mezgeb_checkpoint_age_seconds Age of the newest signed checkpoint.\n");
        out.push_str("# TYPE mezgeb_checkpoint_age_seconds gauge\n");
        let _ = writeln!(out, "mezgeb_checkpoint_age_seconds {age}");
    }
}

async fn handler(State(state): State<AppState>) -> Response {
    let mut body = String::new();
    state.metrics.render(&mut body);
    render_pool(&mut body, &state.pool);
    if let Some(stats) = &state.options.stats {
        render_retries(&mut body, stats);
    }
    if let Some(pool) = &state.metrics_pool {
        render_financial(&mut body, pool, now()).await;
    }
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

/// The `/metrics` route (unauthenticated; restrict it at the network).
pub fn router() -> Router<AppState> {
    Router::new().route("/metrics", get(handler))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_technical_metrics_in_prometheus_text() {
        let m = Metrics::new();
        m.observe_request("GET", 200, Duration::from_millis(3));
        m.observe_request("POST", 500, Duration::from_millis(400));
        m.record_posting("deposit.v1");
        m.record_posting("deposit.v1");
        let mut out = String::new();
        m.render(&mut out);

        assert!(out.contains("mezgeb_http_requests_total{method=\"GET\",status=\"2xx\"} 1"));
        assert!(out.contains("mezgeb_http_requests_total{method=\"POST\",status=\"5xx\"} 1"));
        assert!(out.contains("mezgeb_http_request_duration_seconds_count 2"));
        assert!(out.contains("mezgeb_http_request_duration_seconds_bucket{le=\"+Inf\"} 2"));
        // 3ms lands in the smallest (0.005s) bucket; it is cumulative.
        assert!(out.contains("mezgeb_http_request_duration_seconds_bucket{le=\"0.005\"} 1"));
        assert!(out.contains("mezgeb_postings_total{template=\"deposit.v1\"} 2"));
    }

    #[test]
    fn status_classes_are_bounded() {
        assert_eq!(status_class(204), "2xx");
        assert_eq!(status_class(404), "4xx");
        assert_eq!(status_class(503), "5xx");
        assert_eq!(status_class(100), "1xx");
    }

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(escape("a\"b\\c"), "a\\\"b\\\\c");
    }
}
