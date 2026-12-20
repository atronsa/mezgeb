//! Financial metric collectors (step 3.09, ADR-0031). An empty ledger reports
//! quiet metrics (every query runs and returns nothing), and once balances,
//! open items and a verification run exist they are reported from the cached
//! totals and recorded runs.

mod support;

use mezgeb_core::{Chart, ClientId, Currency, EntryDraft, EntryId, Ledger, Money, Timestamp};
use mezgeb_engine::{PgStore, financial_metrics};
use sqlx::PgConnection;
use support::{Server, TestResult, uuid7};

/// The wallet-provider aged account codes (ops::AGED_ACCOUNTS), passed in by the
/// caller since the engine does not know the policy.
const AGED: &[u16] = &[2020, 2060, 9010, 9030, 9040];

const CHART: &str = r#"
name = "Metrics test"
currency = "ETB"

[[accounts]]
code = 1010
name = "Bank"
type = "asset"
kind = "system"
status = "active"

[[accounts]]
code = 2020
name = "Pending withdrawals"
type = "liability"
kind = "control"
prefix = "wd"
status = "active"

[[accounts]]
code = 2050
name = "Offline escrow"
type = "liability"
kind = "control"
prefix = "vch"
status = "active"

[[accounts]]
code = 9010
name = "Suspense"
type = "liability"
kind = "control"
prefix = "sus"
status = "active"
"#;

async fn db_now(conn: &mut PgConnection) -> Result<Timestamp, sqlx::Error> {
    let micros: i64 =
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint")
            .fetch_one(conn)
            .await?;
    Ok(Timestamp::from_micros(micros))
}

#[tokio::test]
async fn an_empty_ledger_reports_quiet_metrics() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    // Scrape as the read-only role, as the service does: it must read the
    // verifier's tables without any write privilege.
    let mut conn = db.readonly().await?;
    let now = db_now(&mut conn).await?;

    let m = financial_metrics(&mut conn, AGED, now).await?;
    assert!(m.suspense.is_empty(), "no suspense balance");
    assert!(m.escrow.is_empty(), "no escrow");
    assert!(m.clearing.is_empty(), "no open items");
    assert!(m.open_disputes.is_empty(), "no disputes");
    assert!(m.verify.is_none(), "no verification run yet");
    assert!(m.checkpoint_age_seconds.is_none(), "no checkpoint yet");

    db.drop().await?;
    Ok(())
}

#[tokio::test]
async fn balances_open_items_and_the_last_verification_are_reported() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0x9010).parse()?;
    let mut store = PgStore::new(db.app_pool().await?, client);
    let chart = Chart::from_toml(CHART)?;

    let bank: mezgeb_core::AccountId = uuid7(1).parse()?;
    let suspense: mezgeb_core::AccountId = uuid7(2).parse()?;
    let escrow: mezgeb_core::AccountId = uuid7(3).parse()?;
    let pending: mezgeb_core::AccountId = uuid7(4).parse()?;
    store.open_account(bank, &chart, "1010").await?;
    store.open_account(suspense, &chart, "9010:sus-a").await?;
    store.open_account(escrow, &chart, "2050:vch-a").await?;
    store.open_account(pending, &chart, "2020:wd-a").await?;

    // One balanced entry funds all three open items from the bank.
    let etb = |m: i64| Money::from_minor(m, Currency::ETB);
    store
        .post(
            uuid7(10).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(bank, etb(300))
                .credit(suspense, etb(100))
                .credit(escrow, etb(50))
                .credit(pending, etb(150)),
        )
        .await?;

    // A recorded (clean) verification run, written as the verifier role.
    let mut verifier = db.verifier().await?;
    sqlx::query(
        "INSERT INTO verification_runs
             (scope, from_sequence, to_sequence, started_at, finished_at,
              duration_ms, lines_checked, result)
         VALUES ('full', 0, 1, clock_timestamp(), clock_timestamp(), 5, 8, 'clean')",
    )
    .execute(&mut verifier)
    .await?;

    // Scrape as the read-only role.
    let mut conn = db.readonly().await?;
    let now = db_now(&mut conn).await?;
    let m = financial_metrics(&mut conn, AGED, now).await?;

    assert_eq!(m.suspense.len(), 1, "one suspense currency");
    assert_eq!(m.suspense[0].currency, "ETB");
    assert_eq!(m.suspense[0].minor, 100);

    assert_eq!(m.escrow.len(), 1);
    assert_eq!(m.escrow[0].minor, 50);

    let pending_item = m
        .clearing
        .iter()
        .find(|c| c.code == 2020)
        .expect("2020 is an open item");
    assert_eq!(pending_item.open_items, 1);
    assert!(pending_item.oldest_age_seconds >= 0);
    assert!(
        m.clearing.iter().any(|c| c.code == 9010),
        "9010 is also an aged open item"
    );

    let verify = m.verify.expect("a verification run was recorded");
    assert!(verify.clean, "the last run was clean");
    assert!(verify.age_seconds >= 0 && verify.age_seconds < 3600);

    assert!(m.open_disputes.is_empty());
    assert!(m.checkpoint_age_seconds.is_none());

    db.drop().await?;
    Ok(())
}
