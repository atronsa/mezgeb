//! End-to-end test of `mezgeb-cli import` (step 3.14): replay the committed
//! sample snapshot (`migration/sample-snapshot.toml`) through the real chart and
//! the real step-3.13 mapping, against a throwaway database, as the app role.
//!
//! It proves the acceptance criteria: the replay reconciles (every account
//! matches or is explained, fee total matches), the two deliberate exceptions
//! are recorded, and a second replay is a no-op that leaves the balances
//! identical (idempotency, keyed on the legacy transaction ids).

#[path = "../../engine/tests/support/mod.rs"]
mod support;

use std::process::Command;

use mezgeb_core::ClientId;
use mezgeb_engine::create_client;
use support::{Server, TestResult, uuid7};

/// A path under the workspace root, from this crate's manifest directory.
fn root_path(rel: &str) -> String {
    format!("{}/../../{rel}", env!("CARGO_MANIFEST_DIR"))
}

/// Runs `mezgeb-cli import ...`, returning stdout, stderr and success.
fn run_import(url: &str, report: &str) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_mezgeb-cli"))
        .args([
            "import",
            "--snapshot",
            &root_path("migration/sample-snapshot.toml"),
            "--chart",
            &root_path("charts/wallet-provider.toml"),
            "--mapping",
            &root_path("migration/transaction-map.toml"),
            "--client",
            "migration",
            "--report",
            report,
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
async fn replays_a_snapshot_and_reconciles_then_is_idempotent() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;

    // The migration client that owns the postings is an admin-created record.
    let mut admin = db.admin().await?;
    let client: ClientId = uuid7(0x3141).parse()?;
    create_client(&mut admin, client, "migration", 1000, 1000)
        .await
        .expect("create the migration client");

    let url = db.url("mezgeb_app");
    let report = std::env::temp_dir().join(format!("mezgeb-import-{}.md", uuid7(0xa11ce)));
    let report_path = report.to_str().expect("a utf-8 temp path");

    // First replay: the opening entry and the six template transactions post;
    // the two exceptions are recorded; every account reconciles.
    let (out, err, ok) = run_import(&url, report_path);
    assert!(ok, "import failed:\n{out}\n{err}");
    assert!(out.contains("replay PASS"), "stdout was:\n{out}");
    assert!(out.contains("7 posted"), "stdout was:\n{out}");
    assert!(out.contains("0 already present"), "stdout was:\n{out}");
    assert!(out.contains("2 exception(s)"), "stdout was:\n{out}");
    assert!(
        out.contains("4 matched, 4 explained, 0 unexplained"),
        "stdout was:\n{out}"
    );
    assert!(out.contains("fee total matches"), "stdout was:\n{out}");

    // The report names both exceptions and the result.
    let report_text = std::fs::read_to_string(&report)?;
    assert!(
        report_text.contains("t007 [bank_fee_charged]"),
        "{report_text}"
    );
    assert!(report_text.contains("t008 [p2p_send]"), "{report_text}");
    assert!(
        report_text.contains("PASS — 4 matched, 4 explained, 0 unexplained"),
        "{report_text}"
    );

    // Second replay: nothing new posts (keyed on the legacy ids), the two
    // exceptions recur, and the balances are identical.
    let (out2, err2, ok2) = run_import(&url, report_path);
    assert!(ok2, "rerun failed:\n{out2}\n{err2}");
    assert!(out2.contains("replay PASS"), "rerun stdout was:\n{out2}");
    assert!(out2.contains("0 posted"), "rerun stdout was:\n{out2}");
    assert!(
        out2.contains("7 already present"),
        "rerun stdout was:\n{out2}"
    );
    assert!(out2.contains("2 exception(s)"), "rerun stdout was:\n{out2}");
    assert!(
        out2.contains("4 matched, 4 explained, 0 unexplained"),
        "rerun stdout was:\n{out2}"
    );

    Ok(())
}
