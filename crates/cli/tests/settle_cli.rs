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

/// Runs `mezgeb-cli SUB ARGS... --database-url URL`, returning stdout, stderr
/// and whether it exited 0.
fn run_cli(url: &str, sub: &str, args: &[&str]) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_mezgeb-cli"))
        .arg(sub)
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

/// Runs `mezgeb-cli settle ARGS...`.
fn run_settle(url: &str, args: &[&str]) -> (String, String, bool) {
    run_cli(url, "settle", args)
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

#[tokio::test]
async fn a_bounce_returns_funds_and_payout_is_idempotent() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0xb0ce).parse()?;
    let chart = Chart::from_toml(CHART)?;
    let chart_file = std::env::temp_dir().join(format!("mezgeb-settle-b-{}.toml", uuid7(0xbbbb)));
    std::fs::write(&chart_file, CHART)?;
    let chart_path = chart_file.to_str().expect("a utf-8 temp path");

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
    let mut store = PgStore::new(db.app_pool().await?, client);
    store
        .post(
            uuid7(20).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(account(BANK)?, etb(10_000))
                .credit(account(COFFEE)?, etb(10_000)),
        )
        .await?;
    store
        .post(
            uuid7(21).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(account(BANK)?, etb(5_000))
                .credit(account(TEA)?, etb(5_000)),
        )
        .await?;

    let url = db.url("mezgeb_app");
    let cycle = "2099-06-01";
    let (_out, stderr, ok) = run_settle(&url, &["--cycle", cycle, "--chart", chart_path]);
    assert!(ok, "settle failed: {stderr}");

    // Coffee's payout clears; the bank bounces tea's, so tea's funds come back.
    let (out, stderr, ok) = run_cli(
        &url,
        "payout",
        &[
            "--cycle",
            cycle,
            "--chart",
            chart_path,
            "--bounced",
            "merch-tea",
        ],
    );
    assert!(ok, "payout failed: {stderr}");
    assert!(
        out.contains("merch-coffee: sent 100.00"),
        "coffee cleared:\n{out}"
    );
    assert!(
        out.contains("merch-tea: failed 50.00"),
        "tea bounced:\n{out}"
    );
    assert!(out.contains("1 sent, 1 failed"), "one each:\n{out}");

    let mut conn = db.app().await?;
    // The bank paid out only coffee's 100.00 (tea never left).
    let (bank_d, bank_c) = code_sums(&mut conn, 1010).await;
    assert_eq!(bank_d - bank_c, 5_000, "only coffee's payout left the bank");
    // Tea is owed its 50.00 again; coffee is settled.
    let tea: i64 =
        sqlx::query_scalar("SELECT credits_total - debits_total FROM accounts WHERE id = $1")
            .bind(account(TEA)?.as_uuid())
            .fetch_one(&mut conn)
            .await?;
    assert_eq!(tea, 5_000, "the bounce returned tea's funds");
    let statuses: Vec<String> =
        sqlx::query_scalar("SELECT status FROM settlement_batches ORDER BY status")
            .fetch_all(&mut conn)
            .await?;
    assert_eq!(statuses, vec!["failed".to_owned(), "sent".to_owned()]);

    // Running the payout again changes nothing: the batches are closed, no
    // outcome is posted twice.
    let (_out, stderr, ok) = run_cli(
        &url,
        "payout",
        &[
            "--cycle",
            cycle,
            "--chart",
            chart_path,
            "--bounced",
            "merch-tea",
        ],
    );
    assert!(ok, "payout rerun failed: {stderr}");
    let (bank_d2, bank_c2) = code_sums(&mut conn, 1010).await;
    assert_eq!(bank_d2 - bank_c2, 5_000, "the rerun moves no more money");
    let outcomes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM journal_entries WHERE idempotency_key LIKE 'payout-%'",
    )
    .fetch_one(&mut conn)
    .await?;
    assert_eq!(outcomes, 2, "two outcomes in all, not four");

    db.drop().await?;
    Ok(())
}

/// The total debits and credits over all accounts of a chart code, in minor
/// units. The signed balance is debits − credits for an asset (1010) and the
/// reverse for a liability (2030, 2040).
async fn code_sums(conn: &mut sqlx::PgConnection, code: i16) -> (i64, i64) {
    let row: (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT sum(debits_total)::bigint, sum(credits_total)::bigint FROM accounts WHERE code = $1",
    )
    .bind(code)
    .fetch_one(conn)
    .await
    .expect("sums query");
    (row.0.unwrap_or(0), row.1.unwrap_or(0))
}

#[tokio::test]
async fn a_thirty_day_run_reconciles() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0xd30e).parse()?;
    let chart = Chart::from_toml(CHART)?;
    let chart_file = std::env::temp_dir().join(format!("mezgeb-settle-30-{}.toml", uuid7(0xdddd)));
    std::fs::write(&chart_file, CHART)?;
    let chart_path = chart_file.to_str().expect("a utf-8 temp path");

    // One bank and three merchants, opened so the builder can see them.
    const MERCHANTS: u64 = 3;
    let mut conn = db.app().await?;
    open_account_keyed(
        &mut conn,
        client,
        &IdempotencyKey::new("open-bank".to_owned())?,
        account(BANK)?,
        &chart,
        "1010",
    )
    .await?;
    for m in 0..MERCHANTS {
        open_account_keyed(
            &mut conn,
            client,
            &IdempotencyKey::new(format!("open-m{m}"))?,
            account(100 + m)?,
            &chart,
            &format!("2030:merch-m{m}"),
        )
        .await?;
    }
    drop(conn);

    let mut store = PgStore::new(db.app_pool().await?, client);
    let url = db.url("mezgeb_app");
    let mut entry_seq = 1_000u64;
    let mut next_entry = || {
        entry_seq += 1;
        entry_seq
    };

    // Thirty cycles. Each day some merchants take a payment (and now and then a
    // refund); the cycle is settled, then the bank clears the payouts — bouncing
    // a deterministic few, whose funds come back for a later cycle.
    for day in 0..30u64 {
        let cycle = format!("2027-01-{:02}", day + 1);
        for m in 0..MERCHANTS {
            // A payment most days; amounts vary but are fixed per (day, merchant).
            let paid_today = (day + m) % 4 != 0;
            if paid_today {
                let minor = 1_000 + i64::try_from((day * 7 + m * 13) % 50).unwrap_or(0) * 100;
                store
                    .post(
                        uuid7(next_entry()).parse::<EntryId>()?,
                        EntryDraft::default()
                            .debit(account(BANK)?, etb(minor))
                            .credit(account(100 + m)?, etb(minor)),
                    )
                    .await?;
            }
            // An occasional refund, only when a payment this day covers it, so
            // the merchant balance never goes negative.
            if paid_today && (day + m) % 5 == 0 {
                store
                    .post(
                        uuid7(next_entry()).parse::<EntryId>()?,
                        EntryDraft::default()
                            .debit(account(100 + m)?, etb(300))
                            .credit(account(BANK)?, etb(300)),
                    )
                    .await?;
            }
        }

        let (_out, stderr, ok) = run_settle(&url, &["--cycle", &cycle, "--chart", chart_path]);
        assert!(ok, "settle {cycle} failed: {stderr}");

        // The bank bounces one merchant's payout on some days; its funds return.
        let mut payout_args = vec!["--cycle", cycle.as_str(), "--chart", chart_path];
        let bounce = format!("merch-m{}", day % MERCHANTS);
        if day % 3 == 0 {
            payout_args.push("--bounced");
            payout_args.push(&bounce);
        }
        let (_out, stderr, ok) = run_cli(&url, "payout", &payout_args);
        assert!(ok, "payout {cycle} failed: {stderr}");
    }

    // Reconciliation. The platform holds no equity and charges no fee, so its one
    // asset must equal its liabilities exactly: bank 1010 == merchant 2030 +
    // pending 2040. If a single santim were lost or conjured over the 30 days,
    // this would not hold.
    let mut conn = db.app().await?;
    let (bank_d, bank_c) = code_sums(&mut conn, 1010).await;
    let (m_d, m_c) = code_sums(&mut conn, 2030).await;
    let (p_d, p_c) = code_sums(&mut conn, 2040).await;
    let bank = bank_d - bank_c;
    let merchant = m_c - m_d;
    let pending = p_c - p_d;
    assert_eq!(bank, merchant + pending, "assets equal liabilities");

    // The trial balance balances (double entry held across every posting).
    let (debits, credits): (i64, i64) = {
        let row: (Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT sum(debits_total)::bigint, sum(credits_total)::bigint FROM accounts",
        )
        .fetch_one(&mut conn)
        .await?;
        (row.0.unwrap_or(0), row.1.unwrap_or(0))
    };
    assert_eq!(debits, credits, "the trial balance balances");

    // Every batch is one per (merchant, cycle), and each closed batch's pending
    // account is empty while each held one still carries its payable.
    let (batches, pairs): (i64, i64) = {
        let row: (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(DISTINCT (merchant, cycle)) FROM settlement_batches",
        )
        .fetch_one(&mut conn)
        .await?;
        row
    };
    assert_eq!(batches, pairs, "one batch per merchant per cycle");
    assert!(batches > 0, "the run built batches");

    let held_pending: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(payable), 0)::bigint FROM settlement_batches WHERE status = 'held'",
    )
    .fetch_one(&mut conn)
    .await?;
    assert_eq!(
        held_pending, pending,
        "held batches account for the pending balance"
    );

    let (sent, failed): (i64, i64) = {
        let row: (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE status = 'sent'), \
                    count(*) FILTER (WHERE status = 'failed') FROM settlement_batches",
        )
        .fetch_one(&mut conn)
        .await?;
        row
    };
    assert!(sent > 0, "payouts cleared");
    assert!(failed > 0, "some payouts bounced and returned funds");

    db.drop().await?;
    Ok(())
}
