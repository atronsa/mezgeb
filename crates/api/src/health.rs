//! Liveness and readiness endpoints for zero-downtime deploys (step 3.11,
//! [ADR-0033] §5).
//!
//! A deploy starts the new version beside the old one and does not shift
//! traffic to it until it reports ready; if it never does, the deploy rolls
//! back (`scripts/deploy.sh`). Two unauthenticated, cheap endpoints drive that:
//!
//! - **`/healthz`** — liveness. The process is up and the event loop answers.
//!   Nothing else; a failing `/healthz` means *restart me*, so it must not
//!   depend on the database (a database blip should not restart every replica).
//! - **`/readyz`** — readiness. The database is reachable *and* the schema is at
//!   least the version this build expects. A failing `/readyz` means *do not
//!   send me traffic yet*, so it must not flip the deploy's rollback by itself.
//!
//! The readiness version check reads the applied migration from
//! `_sqlx_migrations` (the service role is granted SELECT on it in migration
//! 0026). The test is `applied >= expected`, not `==`: during a deploy the new
//! version's migrations are applied *before* the new container starts
//! (`deploy.sh`), so the still-running old version sees a schema newer than it
//! expects — which is correct for it, because every migration is expand/contract
//! ([ADR-0033] §3) and the old version keeps working against the new schema.
//! Only `applied < expected` — this build expects a migration that has not run —
//! means not ready.
//!
//! Like `/metrics`, these are not part of the `v1` API contract; they are
//! operational and meant to be reached from the deploy and monitoring network.
//!
//! [ADR-0033]: ../../docs/adr/0033-deployment-and-ci-cd.md

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use mezgeb_engine::MIGRATOR;
use sqlx::PgPool;

use crate::AppState;

/// The migration version this build expects the schema to be at or past.
fn expected_version() -> i64 {
    MIGRATOR.iter().map(|m| m.version).max().unwrap_or(0)
}

/// The newest migration applied to the database, or an error if it cannot be
/// read (database unreachable, or the schema not yet created).
async fn applied_version(pool: &PgPool) -> Result<i64, sqlx::Error> {
    let version: Option<i64> =
        sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(pool)
            .await?;
    Ok(version.unwrap_or(0))
}

/// Liveness: the process is up. Deliberately independent of the database.
async fn healthz() -> &'static str {
    "ok\n"
}

/// Readiness: the database is reachable and the schema is at least the version
/// this build expects. `200` ready, `503` not — with a reason a deploy log or a
/// person can act on.
async fn readyz(State(state): State<AppState>) -> Response {
    let expected = expected_version();
    match applied_version(&state.pool).await {
        Ok(applied) if applied >= expected => (
            StatusCode::OK,
            format!("ready\nschema {applied} (build expects {expected})\n"),
        )
            .into_response(),
        Ok(applied) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "not ready: schema at {applied}, this build expects {expected}; \
                 run `mezgeb-cli migrate` before starting this version\n"
            ),
        )
            .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("not ready: database unreachable: {error}\n"),
        )
            .into_response(),
    }
}

/// The `/healthz` and `/readyz` routes (unauthenticated; restrict them at the
/// network, as for `/metrics`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expected_version_is_the_migration_head() {
        // The build expects the newest embedded migration; this guards the
        // readiness check against an empty migrator.
        assert!(expected_version() > 0);
    }
}
