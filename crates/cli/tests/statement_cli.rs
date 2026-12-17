//! End-to-end test of `mezgeb-cli statement` (step 3.05): seed real postings
//! through the engine, then run the compiled binary as the read-only role and
//! check the exported CSV reconciles to the ledger.
//!
//! It reuses the engine's throwaway-database harness (one database per run,
//! dropped and fully verified at the end) and drives the real binary through
//! `CARGO_BIN_EXE_mezgeb-cli`, the way a bin-only crate is integration-tested.

#[path = "../../core/tests/common/mod.rs"]
mod common;
#[path = "../../engine/tests/support/mod.rs"]
mod support;

use std::process::Command;
use std::time::Duration;

use mezgeb_core::{AccountId, Chart, ClientId, Currency, EntryDraft, EntryId, Ledger, Money};
use mezgeb_engine::{AsOf, PgStore, PostOptions, trial_balance};
use support::{Server, TestResult, uuid7};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// A time far after every posting, so a full-window statement is identical
/// across invocations (a bare `--to` defaults to "now", which moves).
const FAR: &str = "2100-01-01T00:00:00Z";

fn etb(minor: i64) -> Money {
    Money::from_minor(minor, Currency::ETB)
}

/// A microsecond epoch as RFC 3339, as the CLI expects `--from`/`--to`.
fn rfc3339(micros: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(micros) * 1_000)
        .expect("in range")
        .format(&Rfc3339)
        .expect("formats")
}

/// Runs `mezgeb-cli statement ARGS... --database-url URL`, returning stdout,
/// stderr and whether it exited 0.
fn run_statement(url: &str, args: &[&str]) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_mezgeb-cli"))
        .arg("statement")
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

/// The `line,` rows of a statement CSV.
fn line_rows(csv: &str) -> Vec<&str> {
    csv.lines().filter(|r| r.starts_with("line,")).collect()
}

/// The single row of a kind (`opening` or `closing`).
fn row<'a>(csv: &'a str, kind: &str) -> &'a str {
    csv.lines()
        .find(|r| r.starts_with(&format!("{kind},")))
        .unwrap_or("")
}

#[tokio::test]
async fn statement_csv_reconciles_to_the_ledger() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;

    // ---------------------------------------------------- seed, via the engine
    let client: ClientId = uuid7(0xc11e).parse()?;
    let chart = Chart::from_toml(common::CHART)?;
    let options = PostOptions {
        lock_timeout: Duration::from_secs(20),
        ..PostOptions::default()
    };
    let mut store = PgStore::with_options(db.app_pool_of(2).await?, client, options);

    let bank: AccountId = uuid7(1).parse()?;
    let wallet: AccountId = uuid7(2).parse()?;
    store.open_account(bank, &chart, "1010").await?;
    store
        .open_account(wallet, &chart, "2010:cust-abebe")
        .await?;

    let entry = |n: u64| -> Result<EntryId, mezgeb_core::IdError> { uuid7(1_000 + n).parse() };
    // Two deposits into the wallet (credit, its normal side), then a withdrawal.
    store
        .post(
            entry(1)?,
            EntryDraft::default()
                .debit(bank, etb(100_000))
                .credit(wallet, etb(100_000)),
        )
        .await?;
    store
        .post(
            entry(2)?,
            EntryDraft::default()
                .debit(bank, etb(50_000))
                .credit(wallet, etb(50_000)),
        )
        .await?;

    // A time strictly between the second and third entries, for the window.
    let mut conn = db.app().await?;
    let midpoint: i64 =
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint")
            .fetch_one(&mut conn)
            .await?;

    store
        .post(
            entry(3)?,
            EntryDraft::default()
                .debit(wallet, etb(20_000))
                .credit(bank, etb(20_000)),
        )
        .await?;

    // The wallet's ledger balance now, on its normal side: 1000 + 500 − 200.
    let ledger_balance = trial_balance(&mut conn, AsOf::Now)
        .await?
        .row(wallet)
        .map(|r| r.balance())
        .ok_or("the wallet has no trial-balance row")?;
    assert_eq!(ledger_balance, 130_000);
    let closing_decimal = Money::from_minor(ledger_balance, Currency::ETB).to_decimal_string();

    let url = db.url("mezgeb_readonly");

    // ------------------------------------- the full statement, by chart reference
    let (csv, stderr, ok) = run_statement(&url, &["2010:cust-abebe", "--to", FAR]);
    assert!(ok, "the CLI failed: {stderr}");
    let header = "kind,sequence,recorded_at,entry,side,amount,balance";
    assert_eq!(csv.lines().next(), Some(header));
    // Opening balance: zero, before the wallet had any line.
    assert!(
        row(&csv, "opening").ends_with(",0.00"),
        "{}",
        row(&csv, "opening")
    );
    // Every line in posting order, with the running balance after it.
    let lines = line_rows(&csv);
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains(",credit,1000.00,1000.00"), "{}", lines[0]);
    assert!(lines[1].contains(",credit,500.00,1500.00"), "{}", lines[1]);
    assert!(lines[2].contains(",debit,200.00,1300.00"), "{}", lines[2]);
    // The entry ids are the ones posted, in order.
    assert!(lines[0].contains(&entry(1)?.to_string()));
    assert!(lines[2].contains(&entry(3)?.to_string()));
    // Closing balance reconciles with the account's ledger balance, to the santim.
    assert!(
        row(&csv, "closing").ends_with(&format!(",{closing_decimal}")),
        "closing {:?} != ledger {closing_decimal}",
        row(&csv, "closing")
    );

    // ------------------------------------------- account resolution: by UUID too
    let (csv_by_id, _, ok) = run_statement(&url, &[&wallet.to_string(), "--to", FAR]);
    assert!(ok);
    assert_eq!(
        csv_by_id, csv,
        "the same account by ID gives the same statement"
    );

    // A reference that does not exist is refused, read-only, with no output.
    let (empty, stderr, ok) = run_statement(&url, &["2010:cust-nobody"]);
    assert!(!ok);
    assert!(empty.is_empty());
    assert!(stderr.contains("no account"), "{stderr}");

    // ------------------------------------------- the window [from, to) is honoured
    // From the midpoint: the two deposits are the opening balance (1500), and
    // only the withdrawal falls in the window.
    let from = rfc3339(midpoint);
    let (windowed, stderr, ok) = run_statement(&url, &["2010:cust-abebe", "--from", &from]);
    assert!(ok, "{stderr}");
    assert!(
        row(&windowed, "opening").ends_with(",1500.00"),
        "{}",
        row(&windowed, "opening")
    );
    let windowed_lines = line_rows(&windowed);
    assert_eq!(windowed_lines.len(), 1);
    assert!(windowed_lines[0].contains(",debit,200.00,1300.00"));
    assert!(row(&windowed, "closing").ends_with(",1300.00"));

    // To the midpoint (exclusive): only the two deposits, closing at 1500.
    let (before, _, ok) = run_statement(&url, &["2010:cust-abebe", "--to", &from]);
    assert!(ok);
    assert!(row(&before, "opening").ends_with(",0.00"));
    assert_eq!(line_rows(&before).len(), 2);
    assert!(row(&before, "closing").ends_with(",1500.00"));

    // --------------------------------------------------- --out writes the CSV file
    let path = std::env::temp_dir().join(format!("mezgeb-stmt-{}.csv", std::process::id()));
    let path_str = path.to_str().ok_or("the temp path is not UTF-8")?;
    let (summary, stderr, ok) =
        run_statement(&url, &["2010:cust-abebe", "--to", FAR, "--out", path_str]);
    assert!(ok, "{stderr}");
    assert!(summary.contains("written to"), "{summary}");
    assert!(summary.contains("2010:cust-abebe (ETB)"), "{summary}");
    let file_csv = std::fs::read_to_string(&path)?;
    assert_eq!(
        file_csv, csv,
        "the file holds the same CSV as standard output"
    );
    std::fs::remove_file(&path).ok();

    drop(conn);
    drop(store);
    db.drop().await?;
    Ok(())
}
