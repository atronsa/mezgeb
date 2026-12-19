//! Merchant settlement mechanics (step 3.07, ADR-0027): the payable a merchant
//! is owed as of a cutoff, and the batch/item records.
//!
//! The payable is a function of committed history up to the cutoff, so a refund
//! recorded after it is not paid this cycle (deterministic, §5). A cycle is
//! recorded at most once, so the builder run twice pays once.

mod support;

use mezgeb_core::{
    AccountId, Chart, ClientId, Currency, EntryDraft, EntryId, IdempotencyKey, Ledger, Money,
    Timestamp,
};
use mezgeb_engine::{
    BatchRecord, PgStore, merchants, open_account_keyed, payable_as_of, record_batch, record_items,
};
use support::{Server, TestResult, uuid7};

const CHART: &str = r#"
name = "Settlement chart"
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

const BANK: u64 = 1;
const MERCHANT: u64 = 2;
const STL: u64 = 3;
/// A cutoff far past any entry: everything is payable.
const FAR_FUTURE: i64 = 4_102_444_800_000_000;

fn etb(amount: i64) -> Money {
    Money::from_minor(amount, Currency::ETB)
}

fn account(n: u64) -> Result<AccountId, mezgeb_core::IdError> {
    uuid7(n).parse()
}

/// Opens the chart's accounts through the keyed path, so each records the
/// client that opened it — the owner a settlement is posted for. Returns the
/// store to post through.
async fn setup(db: &support::TestDb) -> Result<(PgStore, ClientId), Box<dyn std::error::Error>> {
    let client: ClientId = uuid7(0xc11e).parse()?;
    let chart = Chart::from_toml(CHART)?;
    let mut conn = db.app().await?;
    for (id, reference, key) in [
        (account(BANK)?, "1010", "open-bank"),
        (account(MERCHANT)?, "2030:merch-coffee", "open-merchant"),
        (account(STL)?, "2040:stl-0001", "open-stl"),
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
    let store = PgStore::new(db.app_pool().await?, client);
    Ok((store, client))
}

/// The recorded_time an entry was posted at, in microseconds.
async fn recorded_micros(
    conn: &mut sqlx::PgConnection,
    entry: EntryId,
) -> Result<i64, Box<dyn std::error::Error>> {
    let micros: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM recorded_time) * 1000000)::bigint
           FROM journal_entries WHERE id = $1",
    )
    .bind(entry.as_uuid())
    .fetch_one(&mut *conn)
    .await?;
    Ok(micros)
}

#[tokio::test]
async fn payable_is_the_net_balance_as_of_the_cutoff() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let (mut store, _client) = setup(&db).await?;

    // A payment owes the merchant 100.00.
    let payment: EntryId = uuid7(100).parse()?;
    store
        .post(
            payment,
            EntryDraft::default()
                .debit(account(BANK)?, etb(10_000))
                .credit(account(MERCHANT)?, etb(10_000)),
        )
        .await?;
    let mut conn = db.app().await?;
    let cutoff = Timestamp::from_micros(recorded_micros(&mut conn, payment).await?);

    // A refund, recorded after that cutoff, gives 40.00 back.
    let refund: EntryId = uuid7(101).parse()?;
    store
        .post(
            refund,
            EntryDraft::default()
                .debit(account(MERCHANT)?, etb(4_000))
                .credit(account(BANK)?, etb(4_000)),
        )
        .await?;

    let mut conn = db.app().await?;
    let far = Timestamp::from_micros(FAR_FUTURE);
    assert_eq!(
        payable_as_of(&mut conn, account(MERCHANT)?, far).await?,
        6_000,
        "both postings: 100.00 owed less the 40.00 refund"
    );
    assert_eq!(
        payable_as_of(&mut conn, account(MERCHANT)?, cutoff).await?,
        10_000,
        "as of the payment's time the later refund is not in it"
    );
    let before = Timestamp::from_micros(cutoff.as_micros() - 1);
    assert_eq!(
        payable_as_of(&mut conn, account(MERCHANT)?, before).await?,
        0,
        "before the payment, nothing is owed"
    );

    db.drop().await?;
    Ok(())
}

#[tokio::test]
async fn a_cycle_is_recorded_once_and_lists_its_items() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let (mut store, _client) = setup(&db).await?;

    let payment: EntryId = uuid7(200).parse()?;
    store
        .post(
            payment,
            EntryDraft::default()
                .debit(account(BANK)?, etb(10_000))
                .credit(account(MERCHANT)?, etb(10_000)),
        )
        .await?;

    let far = Timestamp::from_micros(FAR_FUTURE);
    let batch = BatchRecord {
        id: uuid7(900).parse()?,
        merchant: account(MERCHANT)?,
        cycle: "2026-12-01".to_owned(),
        cutoff: far,
        payable: 10_000,
        currency: Currency::ETB,
        stl_account: account(STL)?,
        hold_entry: payment,
        created_at: far,
    };

    let mut conn = db.app().await?;
    assert!(
        record_batch(&mut conn, &batch).await?,
        "the first build records the batch"
    );
    // A second build of the same cycle, even with a new id, records nothing.
    let again = BatchRecord {
        id: uuid7(901).parse()?,
        ..batch.clone()
    };
    assert!(
        !record_batch(&mut conn, &again).await?,
        "the cycle is recorded once"
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM settlement_batches WHERE merchant = $1 AND cycle = '2026-12-01'",
    )
    .bind(account(MERCHANT)?.as_uuid())
    .fetch_one(&mut conn)
    .await?;
    assert_eq!(count, 1, "one batch for the cycle");

    // Items are the merchant's postings up to the cutoff, idempotent on rerun.
    let inserted = record_items(&mut conn, batch.id, account(MERCHANT)?, far).await?;
    assert_eq!(inserted, 1, "the one merchant line is recorded");
    let again = record_items(&mut conn, batch.id, account(MERCHANT)?, far).await?;
    assert_eq!(again, 0, "a rerun records nothing");
    let item_amount: i64 =
        sqlx::query_scalar("SELECT amount_minor FROM settlement_items WHERE batch_id = $1")
            .bind(batch.id)
            .fetch_one(&mut conn)
            .await?;
    assert_eq!(
        item_amount, 10_000,
        "the item is the credit, owed to the merchant"
    );

    db.drop().await?;
    Ok(())
}

#[tokio::test]
async fn merchants_lists_the_open_merchant_accounts() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let (_store, client) = setup(&db).await?;

    let mut conn = db.app().await?;
    let found = merchants(&mut conn).await?;
    assert_eq!(found.len(), 1, "one merchant account");
    let merchant = &found[0];
    assert_eq!(merchant.account, account(MERCHANT)?);
    assert_eq!(
        merchant.client, client,
        "owned by the client that opened it"
    );
    assert_eq!(merchant.sub_account, "merch-coffee");
    assert_eq!(merchant.currency, Currency::ETB);

    db.drop().await?;
    Ok(())
}
