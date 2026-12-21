//! Grant guards (step 3.12, ADR-0035 section 4-5): the running service's role,
//! `mezgeb_app`, is a non-superuser that can only SELECT, INSERT and do
//! column-scoped UPDATEs. It must not be able to change the schema, empty a
//! table, disable the append-only triggers, or delete history -- the roadmap
//! 3.12 test "the app role cannot ALTER, TRUNCATE or disable triggers (attempt
//! each)", and the DB-layer response to TM-08 and TM-11.
//!
//! Each attempt is expected to fail with PostgreSQL's insufficient-privilege
//! error (SQLSTATE 42501: "must be owner of ..." for the owner-only DDL,
//! "permission denied for table ..." for the ungranted DELETE). The tests run
//! over the `mezgeb_app` connection; without a database they skip.

mod support;

use sqlx::Connection;
use support::{Server, TestResult};

/// True if the error is PostgreSQL's insufficient-privilege (42501): the app
/// role lacks ownership (owner-only DDL) or the privilege (ungranted DELETE).
fn denied_for_privilege(result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>) -> bool {
    match result {
        Err(sqlx::Error::Database(e)) => e.code().as_deref() == Some("42501"),
        _ => false,
    }
}

#[tokio::test]
async fn the_app_role_cannot_change_the_schema_or_delete_history() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let mut app = db.app().await?;

    let attempt = |sql: &'static str| sqlx::query(sql);

    // ALTER: the app role does not own the tables, so it cannot add, drop or
    // retype a column -- it cannot change the data shape under the service.
    assert!(
        denied_for_privilege(
            attempt("ALTER TABLE accounts ADD COLUMN sneaky integer")
                .execute(&mut app)
                .await
        ),
        "the app role must not ALTER a table"
    );

    // TRUNCATE: the app role has no TRUNCATE privilege -- it cannot empty the
    // journal in one statement (which also bypasses the row triggers).
    assert!(
        denied_for_privilege(attempt("TRUNCATE journal_entries").execute(&mut app).await),
        "the app role must not TRUNCATE a table"
    );

    // DISABLE TRIGGER: disabling a trigger needs ownership of the table, so the
    // app role cannot switch off the append-only guard before tampering.
    assert!(
        denied_for_privilege(
            attempt("ALTER TABLE journal_entries DISABLE TRIGGER ALL")
                .execute(&mut app)
                .await
        ),
        "the app role must not disable a table's triggers"
    );

    // DROP TRIGGER: same -- it cannot remove the append-only guard outright.
    assert!(
        denied_for_privilege(
            attempt("DROP TRIGGER journal_entries_append_only ON journal_entries")
                .execute(&mut app)
                .await
        ),
        "the app role must not drop a trigger"
    );

    // DELETE on history: the app role has no DELETE grant on the journal, so it
    // cannot delete an entry (the append-only trigger would also refuse it, but
    // the privilege check refuses it first).
    assert!(
        denied_for_privilege(
            attempt("DELETE FROM journal_entries")
                .execute(&mut app)
                .await
        ),
        "the app role must not DELETE journal rows"
    );

    app.close().await?;
    db.drop().await
}
