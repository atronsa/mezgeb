//! Coordinator Zipf before/after (step 3.03, ADR-0022).
//!
//! Where `batch.rs` measures the engine primitive (`post_batch`) under a uniform
//! workload, this measures the **production coordinator** (`mezgeb-api`'s pool of
//! committers) under the **Zipf** workload the acceptance target names — payments
//! from uniform payers to Zipf-popular merchants, so the hot merchant rows and
//! the global chain head both bite. It compares two phases at equal concurrency:
//!
//! - **solo** — each worker posts one payment per commit (`post_entry_with`), so
//!   every posting serialises on the chain head and on the hot merchant rows;
//! - **coordinator** — each worker submits one payment to the coordinator and
//!   awaits it, exactly as the service's posting path does, so `--committers`
//!   committers batch the concurrent posts and commit in parallel.
//!
//! Each phase runs `--warmup` unmeasured seconds then `--seconds` measured, over
//! the funded wallet/merchant set, and ends in one full ledger verification. The
//! ratio is the relief under contention. A dev-box relative measurement; the
//! absolute T1 acceptance belongs on the pinned reference hardware.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mezgeb_api::batch::{BatchPolicy, Coordinator};
use mezgeb_core::{AccountId, Chart, EntryDraft, EntryId, IdempotencyKey, LedgerError};
use mezgeb_engine::{
    MIGRATOR, PostOptions, PostRequest, Scope, VerifyOptions, post_entry_with, verify,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection, PgPool};
use uuid::Uuid;

use crate::workload::{Mix, Op, Workload};
use crate::{CHART, Config, Error, Result, Rng, Window, client, etb, role, signer, uuid7, wallet};

/// Merchant `n`, with the same id scheme [`crate::realistic`] opens them under.
fn merchant(n: u64) -> Result<AccountId> {
    Ok(uuid7(0x1_0000_0000 + n).parse()?)
}

/// The per-worker RNG seed, the same in both phases so each worker draws the
/// same Zipf payment sequence either way.
fn seed(id: u64) -> u64 {
    id.wrapping_mul(0x2545_f491_4f6c_dd1d) ^ 0x6d65_7a67_6562
}

/// A unit-of-work payment for one drawn op: debit the payer, credit the (Zipf)
/// merchant. A fresh UUIDv7 is the entry id and keeps the idempotency key unique.
fn payment(op: &Op) -> Result<PostRequest> {
    let uuid = Uuid::now_v7();
    let draft = EntryDraft::default()
        .debit(wallet(op.payer)?, etb(op.amount))
        .credit(merchant(op.merchant)?, etb(op.amount));
    Ok(PostRequest::new(
        EntryId::from_uuid(uuid)?,
        client()?,
        IdempotencyKey::new(format!("cz-{uuid}"))?,
        draft,
    ))
}

/// Completed and busy counts of one worker in the measured window.
#[derive(Default)]
struct Count {
    committed: u64,
    busy: u64,
}

/// A worker that posts each payment on a pooled connection, as the service does
/// without the coordinator (the before): it takes a connection per posting, so
/// the pool bounds the real write concurrency however many clients there are.
async fn solo_worker(
    pool: PgPool,
    options: Arc<PostOptions>,
    workload: Arc<Workload>,
    id: u64,
    window: Window,
) -> Result<Count> {
    let mut rng = Rng(seed(id));
    let mut count = Count::default();
    while Instant::now() < window.end {
        let op = workload.next(&mut rng);
        let measured = Instant::now() >= window.measure_from;
        let result = match pool.acquire().await {
            Ok(mut conn) => post_entry_with(&mut conn, payment(&op)?, &options).await,
            Err(error) => Err(LedgerError::Storage(error.to_string())),
        };
        match result {
            Ok(_) if measured => count.committed += 1,
            Ok(_) => {}
            Err(LedgerError::Busy) if measured => count.busy += 1,
            Err(LedgerError::Busy) => {}
            Err(error) => return Err(Box::new(error)),
        }
    }
    Ok(count)
}

/// A worker that submits each payment to the shared committer (the after).
async fn coordinator_worker(
    coordinator: Coordinator,
    workload: Arc<Workload>,
    id: u64,
    window: Window,
) -> Result<Count> {
    let mut rng = Rng(seed(id));
    let mut count = Count::default();
    while Instant::now() < window.end {
        let op = workload.next(&mut rng);
        let measured = Instant::now() >= window.measure_from;
        match coordinator.submit(payment(&op)?).await {
            Ok(_) if measured => count.committed += 1,
            Ok(_) => {}
            Err(LedgerError::Busy) if measured => count.busy += 1,
            Err(LedgerError::Busy) => {}
            Err(error) => return Err(Box::new(error)),
        }
    }
    Ok(count)
}

/// Totals a phase's workers into (committed, busy, entries/s).
fn totals(counts: Vec<Count>, seconds: u64) -> (u64, u64, f64) {
    let committed: u64 = counts.iter().map(|c| c.committed).sum();
    let busy: u64 = counts.iter().map(|c| c.busy).sum();
    (committed, busy, committed as f64 / seconds as f64)
}

/// A measured window of `warmup` unmeasured then `seconds` measured seconds.
fn window(config: &Config) -> Window {
    let start = Instant::now();
    let measure_from = start + Duration::from_secs(config.warmup);
    Window {
        start,
        measure_from,
        end: measure_from + Duration::from_secs(config.seconds),
    }
}

pub(crate) async fn run(config: Config) -> Result<bool> {
    let max = config.coordinator; // validated >= 2
    let fill = Duration::from_millis(config.window_ms);
    let workload = Arc::new(Workload::new(
        config.wallets,
        config.merchants,
        config.zipf,
        Mix::parse("payment=100")?,
    )?);

    let admin: PgConnectOptions = config.database_url.parse()?;
    let mut probe = PgConnection::connect_with(&admin).await?;
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&mut probe)
        .await?;
    probe.close().await?;

    let database = format!("mezgeb_coordbench_{}", std::process::id());
    let mut superuser = PgConnection::connect_with(&admin).await?;
    superuser
        .execute(sqlx::AssertSqlSafe(format!(
            "CREATE DATABASE {database} OWNER mezgeb_owner"
        )))
        .await?;

    let config = Arc::new(config);
    let result = async {
        let mut owner =
            PgConnection::connect_with(&role(&admin, &database, "mezgeb_owner")).await?;
        MIGRATOR.run(&mut owner).await?;
        owner.close().await?;
        // A fixed pool models the service as it ships (MEZGEB_DB_POOL, default
        // 16) plus a little headroom, so the before is pool-bound however many
        // clients there are, and the baseline is the same across a concurrency
        // sweep. The coordinator uses one of these connections for its committer.
        let pool_size = 20u32;
        let pool = PgPoolOptions::new()
            .max_connections(pool_size)
            .connect_with(role(&admin, &database, "mezgeb_app"))
            .await?;
        signer().register(&mut *pool.acquire().await?).await?;
        let chart = Arc::new(Chart::from_toml(CHART)?);
        crate::realistic::setup(&pool, &chart, config.wallets, config.merchants).await?;

        let options = Arc::new(PostOptions {
            signer: Some(signer()),
            ..PostOptions::default()
        });

        // Phase 1: solo.
        let solo_window = window(&config);
        let solo_tasks: Vec<_> = (0..config.workers)
            .map(|id| {
                tokio::spawn(solo_worker(
                    pool.clone(),
                    Arc::clone(&options),
                    Arc::clone(&workload),
                    id,
                    solo_window,
                ))
            })
            .collect();
        let mut solo_counts = Vec::new();
        for task in solo_tasks {
            solo_counts.push(task.await??);
        }
        let (solo, solo_busy, solo_rate) = totals(solo_counts, config.seconds);

        // Phase 2: the coordinator.
        let coordinator = Coordinator::start(
            pool.clone(),
            (*options).clone(),
            BatchPolicy {
                committers: config.committers,
                max,
                window: fill,
            },
        );
        let coord_window = window(&config);
        let coord_tasks: Vec<_> = (0..config.workers)
            .map(|id| {
                tokio::spawn(coordinator_worker(
                    coordinator.clone(),
                    Arc::clone(&workload),
                    id,
                    coord_window,
                ))
            })
            .collect();
        let mut coord_counts = Vec::new();
        for task in coord_tasks {
            coord_counts.push(task.await??);
        }
        let (batched, batched_busy, batched_rate) = totals(coord_counts, config.seconds);
        drop(coordinator); // close the committer so it drains and exits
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
        Ok::<_, Error>((
            solo,
            solo_busy,
            solo_rate,
            batched,
            batched_busy,
            batched_rate,
        ))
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
    let (solo, solo_busy, solo_rate, batched, batched_busy, batched_rate) = result?;

    println!(
        "coordinator Zipf before/after · PostgreSQL {version} · {} clients · pool 20 · \
         payment-only · {} s warm-up + {} s measured · {} wallets · {} merchants · Zipf {} · \
         {} committers · batch {max} · window {} ms",
        config.workers,
        config.warmup,
        config.seconds,
        config.wallets,
        config.merchants,
        config.zipf,
        config.committers,
        config.window_ms,
    );
    println!();
    println!("| phase | committers | entries/commit | entries | entries/s | busy |");
    println!("|---|---:|---:|---:|---:|---:|");
    println!("| solo        | - | 1      | {solo} | {solo_rate:.0} | {solo_busy} |");
    println!(
        "| coordinator | {} | <= {max} | {batched} | {batched_rate:.0} | {batched_busy} |",
        config.committers,
    );
    println!();
    if solo_rate > 0.0 {
        println!(
            "relief under Zipf: {:.1}x more entries per second ({:.0} -> {:.0})",
            batched_rate / solo_rate,
            solo_rate,
            batched_rate,
        );
    }
    Ok(true)
}
