//! Multi-currency guard (step 3.08, ADR-0028). Multi-currency is structurally
//! supported — money carries its currency, the `currencies` table lists many,
//! and both the core and the database balance an entry **per currency** — but
//! only ETB is *enabled*: the deployment runs a single-currency chart, so no
//! second-currency account exists to post to.
//!
//! These tests pin both halves: a USD entry is rejected while only ETB accounts
//! exist, and the moment a USD chart opens USD accounts in the same database,
//! per-currency balancing works with no schema change.

mod support;

use mezgeb_core::{AccountId, Chart, ClientId, Currency, EntryDraft, EntryId, Ledger, Money};
use mezgeb_engine::PgStore;
use support::{Server, TestResult, uuid7};

const ETB_CHART: &str = r#"
name = "ETB enabled"
currency = "ETB"

[[accounts]]
code = 1010
name = "Bank"
type = "asset"
kind = "system"
status = "active"

[[accounts]]
code = 2010
name = "Customer wallets"
type = "liability"
kind = "control"
prefix = "cust"
status = "active"
"#;

/// A second, USD chart — what "enabling USD" would deploy. Its bank account is a
/// different code (1020) so it does not collide with the ETB chart's 1010.
const USD_CHART: &str = r#"
name = "USD enabled"
currency = "USD"

[[accounts]]
code = 1020
name = "Bank (USD)"
type = "asset"
kind = "system"
status = "active"

[[accounts]]
code = 2010
name = "Customer wallets (USD)"
type = "liability"
kind = "control"
prefix = "cust"
status = "active"
"#;

fn account(n: u64) -> Result<AccountId, mezgeb_core::IdError> {
    uuid7(n).parse()
}

/// Only ETB accounts exist, so a USD posting has nowhere to book and is
/// rejected — the enablement boundary (ADR-0028). An ETB posting over the same
/// accounts is fine, to show it is the currency that is refused, not the entry.
#[tokio::test]
async fn a_usd_entry_is_rejected_while_only_etb_is_enabled() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0xe7b).parse()?;
    let mut store = PgStore::new(db.app_pool().await?, client);
    let chart = Chart::from_toml(ETB_CHART)?;
    let bank = account(1)?;
    let wallet = account(2)?;
    store.open_account(bank, &chart, "1010").await?;
    store
        .open_account(wallet, &chart, "2010:cust-abebe")
        .await?;

    // An ETB entry over the two accounts posts.
    store
        .post(
            uuid7(10).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(bank, Money::from_minor(10_000, Currency::ETB))
                .credit(wallet, Money::from_minor(10_000, Currency::ETB)),
        )
        .await?;

    // The same shape in USD is rejected: there is no USD account to hold it.
    let usd = store
        .post(
            uuid7(11).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(bank, Money::from_minor(10_000, Currency::USD))
                .credit(wallet, Money::from_minor(10_000, Currency::USD)),
        )
        .await;
    assert!(usd.is_err(), "a USD entry on ETB accounts must be rejected");

    db.drop().await?;
    Ok(())
}

/// When a USD chart opens USD accounts in the same database, a USD entry posts
/// and a mixed ETB+USD entry balances **per currency** — no migration, the
/// schema already carries it. An entry that balances in ETB but not in USD is
/// rejected, proving the balance check is per-currency, not overall.
#[tokio::test]
async fn per_currency_balancing_works_when_usd_is_enabled() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0x05d).parse()?;
    let mut store = PgStore::new(db.app_pool().await?, client);
    let etb = Chart::from_toml(ETB_CHART)?;
    let usd = Chart::from_toml(USD_CHART)?;

    let etb_bank = account(1)?;
    let etb_wallet = account(2)?;
    let usd_bank = account(3)?;
    let usd_wallet = account(4)?;
    store.open_account(etb_bank, &etb, "1010").await?;
    store
        .open_account(etb_wallet, &etb, "2010:cust-abebe")
        .await?;
    store.open_account(usd_bank, &usd, "1020").await?;
    store
        .open_account(usd_wallet, &usd, "2010:cust-dollar")
        .await?;

    let etb = |minor: i64| Money::from_minor(minor, Currency::ETB);
    let usd = |minor: i64| Money::from_minor(minor, Currency::USD);

    // A pure-USD entry posts.
    store
        .post(
            uuid7(10).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(usd_bank, usd(5_000))
                .credit(usd_wallet, usd(5_000)),
        )
        .await?;

    // A mixed entry that balances in each currency posts.
    store
        .post(
            uuid7(11).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(etb_bank, etb(10_000))
                .credit(etb_wallet, etb(10_000))
                .debit(usd_bank, usd(2_500))
                .credit(usd_wallet, usd(2_500)),
        )
        .await?;

    // Balanced in ETB but not in USD: rejected, because balance is per currency.
    let lopsided = store
        .post(
            uuid7(12).parse::<EntryId>()?,
            EntryDraft::default()
                .debit(etb_bank, etb(10_000))
                .credit(etb_wallet, etb(10_000))
                .debit(usd_bank, usd(2_500))
                .credit(usd_wallet, usd(2_000)),
        )
        .await;
    assert!(
        lopsided.is_err(),
        "an entry unbalanced in USD must be rejected even though ETB balances"
    );

    db.drop().await?;
    Ok(())
}
