//! End-to-end test of `mezgeb-cli settle` (step 3.07): seed merchant balances
//! through the engine, then run the compiled binary as the app role and check
//! it places one hold per merchant for what the merchant is owed, records the
//! batches, and — run again — pays no merchant twice.
//!
//! It reuses the engine's throwaway-database harness and drives the real binary
//! through `CARGO_BIN_EXE_mezgeb-cli`. The cutoff is proved at the engine level
//! (crates/engine/tests/settlement.rs); here the cycle is far in the future so
//! every seeded posting is in the payable, and the payout is net of the refund.

#[path = "../../core/tests/common/mod.rs"]
mod common;
#[path = "../../engine/tests/support/mod.rs"]
mod support;

use std::process::Command;

use mezgeb_core::{
    AccountId, Chart, ClientId, Currency, EntryDraft, EntryId, IdempotencyKey, Ledger, Money,
};
use mezgeb_engine::{PgStore, open_account_keyed};
use support::{Server, TestResult, uuid7};

const CHART: &str = r#"
name = "Settlement CLI chart"
currency = "ETB"

[[accounts]]
code = 1010
name = "Bank"
type = "asset"
kind = "system"
status = "active"

[[accounts]]
code = 2030
name = "Merchant balances"
type = "liability"
kind = "control"
prefix = "merch"
status = "active"

[[accounts]]
code = 2040
name = "Pending merchant settlements"
type = "liability"
kind = "control"
prefix = "stl"
status = "active"
"#;

/// A cycle far in the future, so its cutoff is after every seeded posting and
/// the payout is the whole balance owed.
const CYCLE: &str = "2099-12-31";

const BANK: u64 = 1;
const COFFEE: u64 = 2;
const TEA: u64 = 3;

fn etb(minor: i64) -> Money {
    Money::from_minor(minor, Currency::ETB)
}

fn account(n: u64) -> Result<AccountId, mezgeb_core::IdError> {
    uuid7(n).parse()
}

/// Runs `mezgeb-cli settle ARGS... --database-url URL`, returning stdout,
/// stderr and whether it exited 0.
fn run_settle(url: &str, args: &[&str]) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_mezgeb-cli"))
        .arg("settle")
        .args(args)
        .arg("--database-url")
        .arg(url)
        .output()
        .expect("the CLI runs");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

#[tokio::test]
async fn settles_each_merchant_once() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0xc11e).parse()?;
    let chart = Chart::from_toml(CHART)?;

    // The builder opens the 2040 account from a chart file given with --chart.
    let chart_file = std::env::temp_dir().join(format!("mezgeb-settle-{}.toml", uuid7(0xcccc)));
    std::fs::write(&chart_file, CHART)?;
    let chart_path = chart_file.to_str().expect("a utf-8 temp path");

    // Open the accounts through the keyed path, so each records its owner (the
    // merchants() listing the builder settles needs `opened_by`).
    let mut conn = db.app().await?;
    for (id, reference, key) in [
        (account(BANK)?, "1010", "open-bank"),
        (account(COFFEE)?, "2030:merch-coffee", "open-coffee"),
        (account(TEA)?, "2030:merch-tea", "open-tea"),
    ] {
        open_account_keyed(
            &mut conn,
            client,
            &IdempotencyKey::new(key.to_owned())?,
            id,
            &chart,
            reference,
        )
        .await?;
    }

    // Coffee is owed 100.00 less a 40.00 refund = 60.00; tea is owed 50.00.
    let mut store = PgStore::new(db.app_pool().await?, client);
    let pay = |to: AccountId, minor: i64| {
        EntryDraft::default()
            .debit(account(BANK).expect("id"), etb(minor))
            .credit(to, etb(minor))
    };
    store
        .post(uuid7(10).parse::<EntryId>()?, pay(account(COFFEE)?, 10_000))
        .await?;
    store
        .post(
            uuid7(11).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(account(COFFEE)?, etb(4_000))
                .credit(account(BANK)?, etb(4_000)),
        )
        .await?;
    store
        .post(uuid7(12).parse::<EntryId>()?, pay(account(TEA)?, 5_000))
        .await?;

    let url = db.url("mezgeb_app");

    // The first run pays each merchant what it is owed, once.
    let (out, stderr, ok) = run_settle(&url, &["--cycle", CYCLE, "--chart", chart_path]);
    assert!(ok, "settle exited non-zero: {stderr}");
    assert!(
        out.contains("merch-coffee: held 60.00"),
        "coffee paid 60.00:\n{out}"
    );
    assert!(
        out.contains("merch-tea: held 50.00"),
        "tea paid 50.00:\n{out}"
    );
    assert!(out.contains("2 paid, 0 skipped"), "two paid:\n{out}");

    let mut conn = db.app().await?;
    let batches: i64 = sqlx::query_scalar("SELECT count(*) FROM settlement_batches")
        .fetch_one(&mut conn)
        .await?;
    assert_eq!(batches, 2, "one batch per merchant");
    // The holds emptied the merchant balances into the 2040 accounts.
    let coffee_balance: i64 =
        sqlx::query_scalar("SELECT credits_total - debits_total FROM accounts WHERE id = $1")
            .bind(account(COFFEE)?.as_uuid())
            .fetch_one(&mut conn)
            .await?;
    assert_eq!(coffee_balance, 0, "coffee's balance is held");

    // The second run is a no-op: every merchant is already held, none paid again.
    let (again, stderr, ok) = run_settle(&url, &["--cycle", CYCLE, "--chart", chart_path]);
    assert!(ok, "the rerun exited non-zero: {stderr}");
    assert!(
        again.contains("already held"),
        "rerun finds the holds:\n{again}"
    );
    assert!(
        again.contains("0 paid, 2 skipped"),
        "rerun pays no one:\n{again}"
    );

    let still: i64 = sqlx::query_scalar("SELECT count(*) FROM settlement_batches")
        .fetch_one(&mut conn)
        .await?;
    assert_eq!(still, 2, "the rerun adds no batch");
    let holds: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM journal_entries WHERE idempotency_key LIKE 'settle-%'",
    )
    .fetch_one(&mut conn)
    .await?;
    assert_eq!(holds, 2, "two holds in all, not four");

    db.drop().await?;
    Ok(())
}
