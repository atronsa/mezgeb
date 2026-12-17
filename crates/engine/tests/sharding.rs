//! Account sharding scaffolding (step 3.03, ADR-0023): opening a shardable
//! account materialises its N shard rows, shard 0 is the canonical row, and an
//! ordinary account is still a single row. Nothing posts to the extra shards
//! yet — the credit routing, logical reads and verifier come in later steps.

#[path = "../../core/tests/common/mod.rs"]
mod common;
mod support;

use mezgeb_core::{AccountId, Chart, ClientId, Ledger};
use mezgeb_engine::{PgStore, account_by_reference};
use sqlx::{PgConnection, Row};
use support::{Server, TestResult, uuid7};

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
