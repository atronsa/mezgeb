//! Group-commit before/after benchmark (step 3.03, ADR-0022).
//!
//! The chain head is a single row that every posting locks `FOR UPDATE` as its
//! last step, so concurrent postings serialise through it — the step 3.01 write
//! ceiling. Group commit funnels many entries through one lock acquisition and
//! one flush, so the gain shows up **under concurrency**, as relief of that
//! serialisation. This benchmark therefore runs `--workers` workers closed-loop
//! and compares two phases at equal concurrency:
//!
//! - **solo** — each worker posts one entry per commit (today's behaviour), so
//!   the chain head is taken once per entry;
//! - **batched** — each worker posts `--batch` entries per commit via
//!   [`post_batch`], so the chain head is taken once per batch.
//!
//! Each phase runs for `--seconds` over the funded wallet/merchant set
//! (payment-only, to measure the write path) and reports entries committed per
//! second; the ratio is the contention relief. Both phases end in one full
//! chain-and-balance verification.
//!
//! This is a dev-box relative measurement (ADR-0022's "numbers, and how they
//! will be shown"); the absolute T1 acceptance under the Zipf workload belongs
//! on the pinned reference hardware that 3.01's acceptance runs await.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mezgeb_core::{AccountId, Chart, EntryDraft, EntryId, IdempotencyKey, LedgerError};
use mezgeb_engine::{
    MIGRATOR, PostOptions, PostRequest, Scope, VerifyOptions, post_batch, post_entry_with, verify,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection, PgPool};
use uuid::Uuid;

use crate::{CHART, Config, Error, Result, client, etb, role, signer, uuid7, wallet};

/// Merchant `n`, with the same id scheme the realistic workload uses.
fn merchant(n: u64) -> Result<AccountId> {
    Ok(uuid7(0x1_0000_0000 + n).parse()?)
}

/// A unit payment: debit the wallet, credit the merchant. The entry id is a
/// fresh UUIDv7, which also keeps the idempotency key unique.
fn payment(wallet: AccountId, merchant: AccountId) -> Result<PostRequest> {
    let uuid = Uuid::now_v7();
    let draft = EntryDraft::default()
        .debit(wallet, etb(1))
        .credit(merchant, etb(1));
    Ok(PostRequest::new(
        EntryId::from_uuid(uuid)?,
        client()?,
        IdempotencyKey::new(format!("bb-{uuid}"))?,
        draft,
    ))
}

/// One worker: posts payments closed-loop until `deadline`, `batch` per commit,
/// spreading across the wallet and merchant sets so batches rarely collide on an
/// account row (which would just move the contention). `Busy` and commit-time
/// contention are skipped, not counted, so the batched phase is never flattered.
async fn worker(
    pool: PgPool,
    options: Arc<PostOptions>,
    id: u64,
    wallets: u64,
    merchants: u64,
    batch: usize,
    deadline: Instant,
) -> Result<u64> {
    let mut conn = pool.acquire().await?;
    let mut committed = 0u64;
    let mut step = id;
    while Instant::now() < deadline {
        let mut requests = Vec::with_capacity(batch);
        for _ in 0..batch {
            let payee = wallet(step % wallets)?;
            let merchant = merchant(step % merchants)?;
            requests.push(payment(payee, merchant)?);
            step = step.wrapping_add(1);
        }
        if batch == 1 {
            match post_entry_with(&mut conn, requests.pop().expect("one request"), &options).await {
                Ok(_) => committed += 1,
                Err(LedgerError::Busy | LedgerError::Contention(_)) => {}
                Err(error) => return Err(Box::new(error)),
            }
        } else {
            match post_batch(&mut conn, &requests, &options).await {
                Ok(results) => {
                    for result in results {
                        match result {
                            Ok(_) => committed += 1,
                            Err(LedgerError::Busy | LedgerError::Contention(_)) => {}
                            Err(error) => return Err(Box::new(error)),
                        }
                    }
                }
                Err(LedgerError::Busy | LedgerError::Contention(_)) => {}
                Err(error) => return Err(Box::new(error)),
            }
        }
    }
    Ok(committed)
}

/// Runs one phase at `batch` entries per commit and returns (entries, entries/s).
async fn phase(
    pool: &PgPool,
    options: &Arc<PostOptions>,
    config: &Config,
    batch: usize,
) -> Result<(u64, f64)> {
    let start = Instant::now();
    let deadline = start + Duration::from_secs(config.seconds);
    let tasks: Vec<_> = (0..config.workers)
        .map(|id| {
            tokio::spawn(worker(
                pool.clone(),
                Arc::clone(options),
                id,
                config.wallets,
                config.merchants,
                batch,
                deadline,
            ))
        })
        .collect();
    let mut total = 0u64;
    for task in tasks {
        total += task.await??;
    }
    Ok((total, total as f64 / start.elapsed().as_secs_f64()))
}

pub(crate) async fn run(config: Config) -> Result<bool> {
    let batch = config.batch; // validated >= 2 in `parse`
    let admin: PgConnectOptions = config.database_url.parse()?;
    let mut probe = PgConnection::connect_with(&admin).await?;
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&mut probe)
        .await?;
    probe.close().await?;

    let database = format!("mezgeb_batchbench_{}", std::process::id());
    let mut superuser = PgConnection::connect_with(&admin).await?;
    superuser
        .execute(sqlx::AssertSqlSafe(format!(
            "CREATE DATABASE {database} OWNER mezgeb_owner"
        )))
        .await?;

    let result = async {
        let mut owner =
            PgConnection::connect_with(&role(&admin, &database, "mezgeb_owner")).await?;
        MIGRATOR.run(&mut owner).await?;
        owner.close().await?;
        let pool = PgPoolOptions::new()
            .max_connections(u32::try_from(config.workers + 4)?)
            .connect_with(role(&admin, &database, "mezgeb_app"))
            .await?;
        signer().register(&mut *pool.acquire().await?).await?;
        let chart = Arc::new(Chart::from_toml(CHART)?);
        crate::realistic::setup(&pool, &chart, config.wallets, config.merchants).await?;

        let options = Arc::new(PostOptions {
            signer: Some(signer()),
            ..PostOptions::default()
        });

        let (solo, solo_rate) = phase(&pool, &options, &config, 1).await?;
        let (batched, batched_rate) = phase(&pool, &options, &config, batch).await?;
        pool.close().await;

        let mut verifier =
            PgConnection::connect_with(&role(&admin, &database, "mezgeb_verifier")).await?;
        let verification = verify(
            &mut verifier,
            &VerifyOptions {
                scope: Scope::Full,
                settle: Duration::ZERO,
                record: true,
            },
        )
        .await?;
        verifier.close().await?;
        if !verification.is_clean() {
            return Err(format!("verification is not clean:\n{verification}").into());
        }
        Ok::<(u64, f64, u64, f64), Error>((solo, solo_rate, batched, batched_rate))
    }
    .await;

    match &result {
        Ok(_) => {
            superuser
                .execute(sqlx::AssertSqlSafe(format!(
                    "DROP DATABASE {database} WITH (FORCE)"
                )))
                .await?;
        }
        Err(_) => eprintln!("kept database {database} for inspection"),
    }
    superuser.close().await?;
    let (solo, solo_rate, batched, batched_rate) = result?;

    println!(
        "group-commit before/after · PostgreSQL {version} · {} workers · payment-only · \
         {} s per phase · {} wallets · {} merchants · batch size {batch}",
        config.workers, config.seconds, config.wallets, config.merchants,
    );
    println!();
    println!("| phase | entries/commit | entries | entries/s |");
    println!("|---|---:|---:|---:|");
    println!("| solo    | 1      | {solo} | {solo_rate:.0} |");
    println!("| batched | {batch} | {batched} | {batched_rate:.0} |");
    println!();
    if solo_rate > 0.0 {
        println!(
            "contention relief: {:.1}x more entries per second ({:.0} -> {:.0})",
            batched_rate / solo_rate,
            solo_rate,
            batched_rate,
        );
    }
    Ok(true)
}
