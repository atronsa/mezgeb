//! End-to-end test of `mezgeb-cli shadow-compare` (step 3.15): seed Mezgeb with
//! known postings, then compare it against a legacy "shadow report". A report
//! that agrees passes with zero discrepancies; one with planted divergences is
//! detected and classified (balance, count, fee, missing-in-new, only-in-new),
//! and the Prometheus metrics the discrepancy dashboard reads reflect it.

#[path = "../../core/tests/common/mod.rs"]
mod common;
#[path = "../../engine/tests/support/mod.rs"]
mod support;

use std::process::Command;

use mezgeb_core::{AccountId, Chart, ClientId, Currency, EntryDraft, EntryId, Ledger, Money};
use mezgeb_engine::PgStore;
use support::{Server, TestResult, uuid7};

fn root_path(rel: &str) -> String {
    format!("{}/../../{rel}", env!("CARGO_MANIFEST_DIR"))
}

fn etb(minor: i64) -> Money {
    Money::from_minor(minor, Currency::ETB)
}

fn account(n: u64) -> Result<AccountId, mezgeb_core::IdError> {
    uuid7(n).parse()
}

fn run_shadow(url: &str, legacy: &str, report: &str, metrics: &str) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_mezgeb-cli"))
        .args([
            "shadow-compare",
            "--legacy",
            legacy,
            "--chart",
            &root_path("charts/wallet-provider.toml"),
            "--report",
            report,
            "--metrics",
            metrics,
            "--database-url",
            url,
        ])
        .output()
        .expect("the CLI runs");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

#[tokio::test]
async fn compares_the_two_ledgers_and_classifies_divergence() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0x5ad0).parse()?;
    let chart = Chart::from_toml(common::CHART)?;

    // Seed Mezgeb: a deposit, a transfer, and a payment with a 2.00 fee.
    let mut store = PgStore::new(db.app_pool().await?, client);
    for (id, reference) in [
        (account(1)?, "1010"),
        (account(2)?, "2010:cust-a"),
        (account(3)?, "2010:cust-b"),
        (account(4)?, "4010"),
    ] {
        store.open_account(id, &chart, reference).await?;
    }
    // E1: deposit 3.00 to cust-a. E2: cust-a sends 1.00 to cust-b.
    // E3: cust-a pays cust-b 0.50 with a 0.02 fee.
    store
        .post(
            uuid7(0x10).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(account(1)?, etb(300))
                .credit(account(2)?, etb(300)),
        )
        .await?;
    store
        .post(
            uuid7(0x11).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(account(2)?, etb(100))
                .credit(account(3)?, etb(100)),
        )
        .await?;
    store
        .post(
            uuid7(0x12).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(account(2)?, etb(50))
                .credit(account(3)?, etb(48))
                .credit(account(4)?, etb(2)),
        )
        .await?;

    let url = db.url("mezgeb_app");
    let dir = std::env::temp_dir();
    let tag = uuid7(0x5ad1);
    let legacy = dir.join(format!("mezgeb-legacy-{tag}.toml"));
    let report = dir.join(format!("mezgeb-shadow-{tag}.md"));
    let metrics = dir.join(format!("mezgeb-shadow-{tag}.prom"));
    let (legacy_s, report_s, metrics_s) = (
        legacy.to_str().expect("utf-8"),
        report.to_str().expect("utf-8"),
        metrics.to_str().expect("utf-8"),
    );

    // Resulting Mezgeb balances/counts: 1010 = 3.00 (1 line); cust-a = 1.50
    // (3 lines); cust-b = 1.48 (2 lines); 4010 = 0.02 (1 line).

    // A matching legacy report: zero discrepancies.
    std::fs::write(
        &legacy,
        r#"as_of = "2099-12-31T00:00:00Z"
fee_revenue_total = 2
[[account]]
reference = "1010"
balance = 300
entries = 1
[[account]]
reference = "2010:cust-a"
balance = 150
entries = 3
[[account]]
reference = "2010:cust-b"
balance = 148
entries = 2
[[account]]
reference = "4010"
balance = 2
entries = 1
"#,
    )?;
    let (out, err, ok) = run_shadow(&url, legacy_s, report_s, metrics_s);
    assert!(ok, "clean compare failed:\n{out}\n{err}");
    assert!(out.contains("shadow-compare PASS"), "stdout:\n{out}");
    assert!(out.contains("0 diverging"), "stdout:\n{out}");
    let clean_metrics = std::fs::read_to_string(&metrics)?;
    assert!(
        clean_metrics.contains("mezgeb_shadow_discrepancies{class=\"balance\"} 0"),
        "{clean_metrics}"
    );
    assert!(
        clean_metrics.contains("mezgeb_shadow_fee_divergence 0"),
        "{clean_metrics}"
    );

    // A legacy report with planted divergences:
    //   cust-a balance wrong -> balance; cust-b count wrong -> count;
    //   4010 omitted -> only_in_new; merch-x present only in legacy -> missing_in_new;
    //   fee total wrong -> fee divergence.
    std::fs::write(
        &legacy,
        r#"as_of = "2099-12-31T00:00:00Z"
fee_revenue_total = 999
[[account]]
reference = "1010"
balance = 300
entries = 1
[[account]]
reference = "2010:cust-a"
balance = 99999
entries = 3
[[account]]
reference = "2010:cust-b"
balance = 148
entries = 9
[[account]]
reference = "2030:merch-x"
balance = 500
entries = 1
"#,
    )?;
    let (out2, err2, ok2) = run_shadow(&url, legacy_s, report_s, metrics_s);
    assert!(
        !ok2,
        "divergent compare should fail but passed:\n{out2}\n{err2}"
    );
    assert!(
        out2.contains("shadow-compare DISCREPANCIES"),
        "stdout:\n{out2}"
    );
    assert!(out2.contains("fee total DIVERGES"), "stdout:\n{out2}");

    let report_text = std::fs::read_to_string(&report)?;
    assert!(
        report_text.contains("| 2010:cust-a |") && report_text.contains("balance"),
        "{report_text}"
    );
    assert!(
        report_text.contains("| 2010:cust-b |") && report_text.contains("count"),
        "{report_text}"
    );
    assert!(
        report_text.contains("| 2030:merch-x |") && report_text.contains("missing_in_new"),
        "{report_text}"
    );
    assert!(
        report_text.contains("| 4010 |") && report_text.contains("only_in_new"),
        "{report_text}"
    );

    let metrics_text = std::fs::read_to_string(&metrics)?;
    assert!(
        metrics_text.contains("mezgeb_shadow_discrepancies{class=\"balance\"} 1"),
        "{metrics_text}"
    );
    assert!(
        metrics_text.contains("mezgeb_shadow_discrepancies{class=\"count\"} 1"),
        "{metrics_text}"
    );
    assert!(
        metrics_text.contains("mezgeb_shadow_discrepancies{class=\"missing_in_new\"} 1"),
        "{metrics_text}"
    );
    assert!(
        metrics_text.contains("mezgeb_shadow_discrepancies{class=\"only_in_new\"} 1"),
        "{metrics_text}"
    );
    assert!(
        metrics_text.contains("mezgeb_shadow_fee_divergence 1"),
        "{metrics_text}"
    );

    Ok(())
}
