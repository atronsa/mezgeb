//! The `/metrics` endpoint (step 3.09, ADR-0031): it answers without
//! authentication with Prometheus text that carries the technical metrics
//! (RED, pool, posting retries) and, through the read-only pool the harness
//! wires up, the financial metrics.

mod common;

use std::time::Duration;

use common::{TestResult, TestServer};

#[tokio::test]
async fn metrics_endpoint_exposes_technical_and_financial_metrics() -> TestResult {
    let Some(server) = TestServer::start(Duration::from_secs(30)).await? else {
        return Ok(());
    };

    let response = reqwest::get(format!("{}/metrics", server.base)).await?;
    assert_eq!(response.status(), 200);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert!(
        content_type.starts_with("text/plain"),
        "metrics are text/plain, got {content_type:?}"
    );
    let body = response.text().await?;

    // Technical metrics are always present (their HELP/TYPE lines at least).
    for needle in [
        "# TYPE mezgeb_http_requests_total counter",
        "# TYPE mezgeb_http_request_duration_seconds histogram",
        "mezgeb_http_request_duration_seconds_bucket{le=\"+Inf\"}",
        "mezgeb_db_pool_connections{state=\"in_use\"}",
        "mezgeb_post_attempts_total",
        "mezgeb_post_retries_total{kind=\"serialization\"}",
        // Financial metrics, via the read-only scrape pool.
        "# TYPE mezgeb_suspense_balance_minor gauge",
        "# TYPE mezgeb_escrow_exposure_minor gauge",
        "# TYPE mezgeb_clearing_open_items gauge",
        "# TYPE mezgeb_offline_disputes_open gauge",
    ] {
        assert!(body.contains(needle), "metrics missing {needle:?}:\n{body}");
    }

    server.finish().await
}
