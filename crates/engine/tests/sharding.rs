//! Account sharding scaffolding (step 3.03, ADR-0023): opening a shardable
//! account materialises its N shard rows, shard 0 is the canonical row, and an
//! ordinary account is still a single row. Nothing posts to the extra shards
//! yet — the credit routing, logical reads and verifier come in later steps.

#[path = "../../core/tests/common/mod.rs"]
mod common;
mod support;

use mezgeb_core::{AccountId, Chart, ClientId, Currency, EntryDraft, EntryId, Ledger, Money};
use mezgeb_engine::{
    AsOf, PgStore, account_by_reference, balance_sheet, integrity_report, trial_balance,
};
use sqlx::{PgConnection, Row};
use support::{Server, TestResult, uuid7};
use uuid::Uuid;

fn etb(amount: i64) -> Money {
    Money::from_minor(amount, Currency::ETB)
}

/// The shard a credit with this entry id routes to, over `n` shards. Mirrors
/// the engine's `shard_hash`, so the test pins the routing rule rather than
/// assuming an even spread.
fn expected_shard(raw: &str, n: i64) -> i16 {
    let bits = raw.parse::<Uuid>().expect("uuid").as_u128();
    let folded = (bits ^ (bits >> 64)) as u64;
    let hash = (folded & 0x7fff_ffff_ffff_ffff) as i64;
    (hash % n) as i16
}

const CHART: &str = r#"
name = "Sharding chart"
currency = "ETB"

[[accounts]]
code = 1010
name = "Bank"
type = "asset"
kind = "system"
status = "active"

[[accounts]]
code = 4010
name = "Payment fee revenue"
type = "revenue"
kind = "system"
status = "active"
shards = 4

[[accounts]]
code = 2010
name = "Customer wallets"
type = "liability"
kind = "control"
prefix = "cust"
status = "active"
"#;

/// The (shard, debits_total, credits_total) of every row for a chart code,
/// ordered by shard.
async fn shard_rows(
    conn: &mut PgConnection,
    code: i16,
) -> Result<Vec<(i16, i64, i64)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT shard, debits_total, credits_total FROM accounts
          WHERE code = $1 ORDER BY shard",
    )
    .bind(code)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get("shard"),
                r.get("debits_total"),
                r.get("credits_total"),
            )
        })
        .collect())
}

/// A shardable account opens N physical rows (shards 0..N), each zero-balance;
/// an ordinary account opens exactly one (shard 0).
#[tokio::test]
async fn a_shardable_account_opens_its_shards() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0xc11e).parse()?;
    let mut store = PgStore::new(db.app_pool().await?, client);
    let chart = Chart::from_toml(CHART)?;

    let fee: AccountId = uuid7(1).parse()?;
    store.open_account(fee, &chart, "4010").await?;
    let bank: AccountId = uuid7(2).parse()?;
    store.open_account(bank, &chart, "1010").await?;

    let mut conn = db.app().await?;

    // Fee revenue (shards = 4): four rows, shards 0,1,2,3, all zero.
    let fee_rows = shard_rows(&mut conn, 4010).await?;
    assert_eq!(
        fee_rows,
        vec![(0, 0, 0), (1, 0, 0), (2, 0, 0), (3, 0, 0)],
        "4010 has four zero-balance shards"
    );

    // Bank (not shardable): a single row, shard 0.
    assert_eq!(
        shard_rows(&mut conn, 1010).await?,
        vec![(0, 0, 0)],
        "1010 is one row"
    );

    // Resolution returns the canonical shard-0 row for the reference.
    let resolved = account_by_reference(&mut conn, "4010")
        .await?
        .ok_or("4010 resolves")?;
    assert_eq!(resolved.id(), fee, "account_by_reference gives shard 0");

    db.drop().await?;
    Ok(())
}

/// Crediting a sharded account spreads the credits across its shards by
/// hash(entry_id) mod N, each shard carrying its own running total; the shards
/// sum to the whole amount credited, and debits are untouched.
#[tokio::test]
async fn credits_to_a_sharded_account_spread_across_shards() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0xc11e).parse()?;
    let mut store = PgStore::new(db.app_pool().await?, client);
    let chart = Chart::from_toml(CHART)?;

    let fee: AccountId = uuid7(1).parse()?; // 4010, shards = 4
    store.open_account(fee, &chart, "4010").await?;
    let bank: AccountId = uuid7(2).parse()?; // 1010
    store.open_account(bank, &chart, "1010").await?;

    // Twelve payments, each recognising a fee: debit bank (asset), credit fee
    // revenue. The credit targets shard 0 (what resolution returns); routing
    // sends it to its shard. Tally what each shard should receive.
    const N: i64 = 4;
    const ENTRIES: u64 = 12;
    const AMOUNT: i64 = 100;
    let mut expected = vec![0i64; N as usize];
    for k in 0..ENTRIES {
        let raw = uuid7(2000 + k);
        let entry: EntryId = raw.parse()?;
        expected[expected_shard(&raw, N) as usize] += AMOUNT;
        store
            .post(
                entry,
                EntryDraft::default()
                    .debit(bank, etb(AMOUNT))
                    .credit(fee, etb(AMOUNT)),
            )
            .await?;
    }

    let mut conn = db.app().await?;
    let rows = shard_rows(&mut conn, 4010).await?;
    // Each shard's credits match the routing tally; none was debited.
    let credits: Vec<i64> = rows.iter().map(|(_, _, c)| *c).collect();
    assert_eq!(credits, expected, "credits land on the hashed shards");
    assert!(
        rows.iter().all(|(_, d, _)| *d == 0),
        "a credit never debits a shard"
    );
    // The spread is real (more than one shard used) and the shards sum to the
    // whole fee credited.
    assert!(
        credits.iter().filter(|c| **c > 0).count() > 1,
        "credits actually spread across shards: {credits:?}"
    );
    assert_eq!(
        credits.iter().sum::<i64>(),
        AMOUNT * ENTRIES as i64,
        "the shards sum to every fee credited"
    );

    // The trial balance presents the sharded account as ONE logical line whose
    // credit is the sum of the shards (roadmap §5), and it still balances.
    let tb = trial_balance(&mut conn, AsOf::Now).await?;
    let fee_lines: Vec<_> = tb.rows.iter().filter(|r| r.reference == "4010").collect();
    assert_eq!(
        fee_lines.len(),
        1,
        "one logical line for the sharded account"
    );
    assert_eq!(
        fee_lines[0].credit_balance(),
        AMOUNT * ENTRIES as i64,
        "the logical line sums the shards"
    );
    assert!(
        tb.is_balanced(),
        "the trial balance balances with a sharded account"
    );

    // The balance sheet, built on the trial balance, also balances.
    let bs = balance_sheet(&mut conn, AsOf::Now).await?;
    assert!(
        bs.is_balanced(),
        "the balance sheet balances with a sharded account"
    );

    db.drop().await?;
    Ok(())
}

/// The verifier accepts a well-formed shard set and catches a broken one: the
/// shards of a reference must be the contiguous set 0..N. (The per-shard total
/// and per-currency balance checks already hold, since a shard is an ordinary
/// account.)
#[tokio::test]
async fn the_verifier_checks_shard_set_integrity() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let client: ClientId = uuid7(0xc11e).parse()?;
    let mut store = PgStore::new(db.app_pool().await?, client);
    let chart = Chart::from_toml(CHART)?;
    store
        .open_account(uuid7(1).parse()?, &chart, "4010")
        .await?; // shards = 4
    store
        .open_account(uuid7(2).parse()?, &chart, "1010")
        .await?;

    let mut conn = db.owner().await?;
    let clean = integrity_report(&mut conn).await?;
    assert!(
        clean.is_clean(),
        "a well-formed shard set verifies: {clean:?}"
    );
    assert_eq!(clean.sharded_account_inconsistencies, 0);

    // Punch a gap in the shard set: a stray shard 9 with no 4..8 behind it.
    sqlx::query(
        "INSERT INTO accounts (id, code, name, account_type, currency, shard)
         VALUES (uuidv7(), 4010, 'Payment fee revenue', 'revenue', 'ETB', 9)",
    )
    .execute(&mut conn)
    .await?;
    let broken = integrity_report(&mut conn).await?;
    assert_eq!(
        broken.sharded_account_inconsistencies, 1,
        "a non-contiguous shard set is caught: {broken:?}"
    );

    db.drop().await?;
    Ok(())
}
