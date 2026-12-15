//! Rolling monthly partitions ahead of the calendar (step 3.04, ADR-0024).

mod support;

use mezgeb_engine::{PARTITIONED_TABLES, ensure_partitions_ahead};
use sqlx::{PgConnection, Row};
use support::{Server, TestResult};

/// The `YYYYMM` of the current month and the next `months`, from the database's
/// own clock, so the test and the SQL function agree on "now".
async fn expected_months(conn: &mut PgConnection, months: i32) -> Result<Vec<String>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT to_char(date_trunc('month', now()) + make_interval(months => g), 'YYYYMM')
           FROM generate_series(0, $1) AS g",
    )
    .bind(months)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(|r| r.get::<String, _>(0)).collect())
}

/// Every partitioned table gets the months it will need, the job runs as the
/// service role, and running it again changes nothing.
#[tokio::test]
async fn ensure_partitions_ahead_covers_the_coming_months_and_is_idempotent() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    // The scheduled job connects as the service role, not the owner: the
    // mezgeb_ensure_* functions are SECURITY DEFINER so it need not own CREATE.
    let mut app = db.app().await?;

    let months = 5;
    let expected = expected_months(&mut app, months).await?;

    let first = ensure_partitions_ahead(&mut app, months).await?;
    assert_eq!(first.months_ahead, months);
    assert_eq!(
        first
            .tables
            .iter()
            .map(|t| t.table.as_str())
            .collect::<Vec<_>>(),
        PARTITIONED_TABLES,
        "one entry per partitioned table, in order"
    );
    for table in &first.tables {
        for month in &expected {
            assert!(
                table.present.contains(month),
                "{} should have a partition for {month}; has {:?}",
                table.table,
                table.present
            );
        }
    }
    // The migration bootstraps fewer months than this, so the run did work.
    assert!(
        first.created() > 0,
        "the first run should have created the furthest months"
    );

    // Idempotent: a second run with the same lead creates nothing.
    let second = ensure_partitions_ahead(&mut app, months).await?;
    assert_eq!(
        second.created(),
        0,
        "second run created {:?}",
        second.tables
    );
    assert_eq!(
        second.tables.iter().map(|t| &t.present).collect::<Vec<_>>(),
        first.tables.iter().map(|t| &t.present).collect::<Vec<_>>(),
        "the partitions are unchanged"
    );

    db.drop().await?;
    Ok(())
}

/// A negative lead is treated as zero: only the current month is ensured, and
/// it already exists after migration, so nothing is created.
#[tokio::test]
async fn a_negative_lead_is_treated_as_the_current_month() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let mut app = db.app().await?;

    let report = ensure_partitions_ahead(&mut app, -3).await?;
    assert_eq!(report.created(), 0);
    let this_month = expected_months(&mut app, 0).await?.remove(0);
    for table in &report.tables {
        assert!(
            table.present.contains(&this_month),
            "{} should still have the current month {this_month}",
            table.table
        );
    }

    db.drop().await?;
    Ok(())
}
