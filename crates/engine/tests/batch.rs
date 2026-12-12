//! Group-commit batching (step 3.03, ADR-0022): many postings in one
//! transaction, each isolated by its own savepoint, chained and balanced across
//! the batch exactly as separate commits would be.

#[path = "../../core/tests/common/mod.rs"]
mod common;
mod support;

use mezgeb_core::{
    AccountId, Chart, ClientId, Currency, EntryDraft, EntryId, IdempotencyKey, LedgerError,
    LineDraft, Money, PostingError, Side,
};
use mezgeb_engine::{
    PostOptions, PostRequest, integrity_report, open_account_keyed, post_batch, post_entry_with,
    totals_at,
};
use support::{Server, TestResult, uuid7};

fn etb(amount: i64) -> Money {
    Money::from_minor(amount, Currency::ETB)
}

fn id(n: u64) -> Result<AccountId, mezgeb_core::IdError> {
    uuid7(n).parse()
}

fn entry(n: u64) -> Result<EntryId, mezgeb_core::IdError> {
    uuid7(1_000 + n).parse()
}

fn key(text: &str) -> Result<IdempotencyKey, mezgeb_core::IdempotencyKeyError> {
    IdempotencyKey::new(text)
}

/// A payment: debit the wallet, credit the merchant (the realistic shape).
fn payment(
    n: u64,
    client: ClientId,
    wallet: AccountId,
    merchant: AccountId,
    amount: i64,
) -> Result<PostRequest, Box<dyn std::error::Error>> {
    let mut draft = EntryDraft::default();
    draft.lines.push(LineDraft {
        account: wallet,
        side: Side::Debit,
        amount: etb(amount),
    });
    draft.lines.push(LineDraft {
        account: merchant,
        side: Side::Credit,
        amount: etb(amount),
    });
    Ok(PostRequest::new(
        entry(n)?,
        client,
        key(&format!("pay-{n}"))?,
        draft,
    ))
}

/// Opens a bank, a wallet and a merchant and funds the wallet with `funding`,
/// all under the default options (no signer) so the chain is uniform.
async fn setup(
    conn: &mut sqlx::PgConnection,
    client: ClientId,
    chart: &Chart,
    funding: i64,
) -> Result<(AccountId, AccountId), Box<dyn std::error::Error>> {
    open_account_keyed(conn, client, &key("open-bank")?, id(1)?, chart, "1010").await?;
    open_account_keyed(
        conn,
        client,
        &key("open-wallet")?,
        id(2)?,
        chart,
        "2010:cust-w",
    )
    .await?;
    open_account_keyed(
        conn,
        client,
        &key("open-merchant")?,
        id(3)?,
        chart,
        "2030:merch-m",
    )
    .await?;
    // Fund the wallet: debit the bank, credit the wallet.
    let mut draft = EntryDraft::default();
    draft.lines.push(LineDraft {
        account: id(1)?,
        side: Side::Debit,
        amount: etb(funding),
    });
    draft.lines.push(LineDraft {
        account: id(2)?,
        side: Side::Credit,
        amount: etb(funding),
    });
    let deposit = PostRequest::new(entry(0)?, client, key("deposit")?, draft);
    post_entry_with(conn, deposit, &PostOptions::default()).await?;
    Ok((id(2)?, id(3)?))
}

/// A batch of valid payments commits every entry, and the running balances
/// chain across the batch: each entry sees the one before it.
#[tokio::test]
async fn a_batch_commits_every_entry_and_chains_balances() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let mut conn = db.app().await?;
    let chart = Chart::from_toml(common::CHART)?;
    let client: ClientId = uuid7(0xc11e).parse()?;
    let (wallet, merchant) = setup(&mut conn, client, &chart, 1_000).await?;

    let batch = [
        payment(1, client, wallet, merchant, 100)?,
        payment(2, client, wallet, merchant, 100)?,
        payment(3, client, wallet, merchant, 100)?,
    ];
    let results = post_batch(&mut conn, &batch, &PostOptions::default()).await?;

    // Every entry committed, in order, with consecutive sequences.
    let posted: Vec<_> = results.into_iter().collect::<Result<_, _>>()?;
    assert_eq!(posted.len(), 3);
    assert!(posted[1].sequence() > posted[0].sequence());
    assert!(posted[2].sequence() > posted[1].sequence());

    // The wallet's debit total after each entry chains 100 -> 200 -> 300,
    // i.e. each payment saw the one before it inside the batch (INV-6).
    let wallet_debits = |e: &mezgeb_core::PostedEntry| {
        e.lines()
            .iter()
            .find(|l| l.account() == wallet && l.side() == Side::Debit)
            .map(|l| l.debits_after())
    };
    assert_eq!(wallet_debits(&posted[0]), Some(100));
    assert_eq!(wallet_debits(&posted[1]), Some(200));
    assert_eq!(wallet_debits(&posted[2]), Some(300));

    // Stored totals agree: wallet 1000 credit minus 300 debit, merchant 300.
    let now = mezgeb_core::Timestamp::from_micros(4_000_000_000_000_000);
    assert_eq!(totals_at(&mut conn, wallet, now).await?, (300, 1_000));
    assert_eq!(totals_at(&mut conn, merchant, now).await?, (0, 300));
    assert!(integrity_report(&mut conn).await?.is_clean());
    db.drop().await?;
    Ok(())
}

/// A failing entry rolls back to its own savepoint and is returned to its
/// caller; the rest of the batch still commits, and a later entry sees the
/// earlier committed one — not the rolled-back one.
#[tokio::test]
async fn a_failing_entry_is_isolated_and_the_batch_still_commits() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let mut conn = db.app().await?;
    let chart = Chart::from_toml(common::CHART)?;
    let client: ClientId = uuid7(0xc12e).parse()?;
    let (wallet, merchant) = setup(&mut conn, client, &chart, 150).await?;

    // 100 ok (50 left), 100 overdraws and fails, 50 ok (wallet to zero).
    let batch = [
        payment(1, client, wallet, merchant, 100)?,
        payment(2, client, wallet, merchant, 100)?,
        payment(3, client, wallet, merchant, 50)?,
    ];
    let results = post_batch(&mut conn, &batch, &PostOptions::default()).await?;

    assert!(results[0].is_ok());
    assert!(
        matches!(
            results[1],
            Err(LedgerError::Posting(PostingError::InsufficientFunds { .. }))
        ),
        "expected InsufficientFunds, got {:?}",
        results[1]
    );
    assert!(results[2].is_ok());

    // Entry 3 saw entry 1's 100 (committed), not entry 2's rolled-back 100:
    // its wallet debit total is 150, not 250.
    let third = results[2].as_ref().expect("entry 3 posted");
    let debits_after = third
        .lines()
        .iter()
        .find(|l| l.account() == wallet && l.side() == Side::Debit)
        .map(|l| l.debits_after());
    assert_eq!(debits_after, Some(150));

    // The failed entry left nothing: wallet 150 debit (100 + 50), merchant 150.
    let now = mezgeb_core::Timestamp::from_micros(4_000_000_000_000_000);
    assert_eq!(totals_at(&mut conn, wallet, now).await?, (150, 150));
    assert_eq!(totals_at(&mut conn, merchant, now).await?, (0, 150));
    assert!(integrity_report(&mut conn).await?.is_clean());
    db.drop().await?;
    Ok(())
}
