//! The realistic workload runner (step 3.01).
//!
//! Drives the configurable mix from [`crate::workload`] — payments to
//! Zipf-popular merchants, reversals of earlier payments, and balance reads —
//! against PostgreSQL. It measures throughput and latency **per operation
//! kind**, and, like the baseline, ends every run with a full ledger
//! verification. That is the point of the step: to show not only how many
//! operations the ledger sustains, but that it stays correct under contention
//! and the engine's deadlock retries.
//!
//! This is additive. The baseline scenario benchmark in `main.rs` is
//! untouched and remains the regression reference; this path runs only under
//! `--workload realistic`.
//!
//! Open loop (`--rate`) and closed loop behave exactly as in the baseline:
//! latency is measured from when an operation was *due*.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mezgeb_core::{
    AccountId, ActorId, Authorization, Chart, EntryDraft, EntryId, HoldId, IdempotencyKey, Ledger,
    LedgerError, PositiveAmount, ReasonCode, Timestamp,
};
use mezgeb_engine::{
    CaptureHold, HoldRequest, MIGRATOR, PgStore, PlaceHold, PostOptions, PostRequest, RetryStats,
    Scope, VerifyOptions, capture_hold, get_account, place_hold, post_entry_with, release_hold,
    reverse_entry_with, verify,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection, PgPool};
use uuid::Uuid;

use crate::workload::{Mix, Op, OpKind, Workload};
use crate::{
    CHART, Config, DEPOSIT, Error, Result, Rng, SETUP_TASKS, Window, bank, client, etb, ms,
    percentile, role, signer, uuid7, wallet,
};

/// How many of a worker's un-reversed payments to remember for reversals.
const RECENT_CAP: usize = 256;

/// Merchant `n`, from 0. Its id range is clear of the wallets' (`0x10_000 + n`).
fn merchant(n: u64) -> Result<mezgeb_core::AccountId> {
    Ok(uuid7(0x1_0000_0000 + n).parse()?)
}

fn request(id: EntryId, key: &str, draft: EntryDraft) -> Result<PostRequest> {
    Ok(PostRequest::new(
        id,
        client()?,
        IdempotencyKey::new(key)?,
        draft,
    ))
}

/// Opens the bank, the merchants and the wallets, and funds each wallet.
pub(crate) async fn setup(
    pool: &PgPool,
    chart: &Arc<Chart>,
    wallets: u64,
    merchants: u64,
) -> Result<()> {
    let mut store = PgStore::new(pool.clone(), client()?);
    store.open_account(bank()?, chart, "1010").await?;
    let mut tasks = Vec::new();
    for task in 0..SETUP_TASKS {
        let pool = pool.clone();
        let chart = Arc::clone(chart);
        tasks.push(tokio::spawn(async move {
            let mut store = PgStore::new(pool.clone(), client()?);
            for n in (task..merchants).step_by(SETUP_TASKS as usize) {
                store
                    .open_account(merchant(n)?, &chart, &format!("2020:mer-{n}"))
                    .await?;
            }
            for n in (task..wallets).step_by(SETUP_TASKS as usize) {
                store
                    .open_account(wallet(n)?, &chart, &format!("2010:cust-{n}"))
                    .await?;
            }
            // Setup is not measured, so deposits wait as long as they must.
            // Every deposit serialises on the single bank row, so funding a
            // large wallet set is a long sequential chain; the timeout must
            // cover all of it on slow hardware (a cold dev box), or the last
            // deposits are refused Busy and the run never reaches its window.
            let patient = PostOptions {
                lock_timeout: Duration::from_secs(120),
                ..PostOptions::default()
            };
            let mut conn = pool.acquire().await?;
            for n in (task..wallets).step_by(SETUP_TASKS as usize) {
                let uuid = Uuid::now_v7();
                let deposit = EntryDraft::default()
                    .debit(bank()?, etb(DEPOSIT))
                    .credit(wallet(n)?, etb(DEPOSIT));
                post_entry_with(
                    &mut conn,
                    request(EntryId::from_uuid(uuid)?, &format!("deposit-{n}"), deposit)?,
                    &patient,
                )
                .await?;
            }
            Ok::<(), Error>(())
        }));
    }
    for task in tasks {
        task.await??;
    }
    Ok(())
}

/// The result of one operation against the ledger.
pub(crate) enum Outcome {
    /// Completed (a posting committed, a read returned).
    Done,
    /// Refused with `Busy`: it waited out the lock timeout. The engine's
    /// designed answer to too much contention, so counted, not failed.
    Busy,
}

/// Runs one operation of `kind` and, for a payment, remembers its entry so a
/// later reversal can undo it.
pub(crate) async fn execute(
    pool: &PgPool,
    chart: &Chart,
    options: &PostOptions,
    op: Op,
    kind: OpKind,
    recent: &mut Vec<EntryId>,
) -> Result<Outcome> {
    let mut conn = pool.acquire().await?;
    match kind {
        OpKind::Payment => {
            let uuid = Uuid::now_v7();
            let id = EntryId::from_uuid(uuid)?;
            let draft = EntryDraft::default()
                .debit(wallet(op.payer)?, etb(op.amount))
                .credit(merchant(op.merchant)?, etb(op.amount));
            match post_entry_with(
                &mut conn,
                request(id, &format!("pay-{uuid}"), draft)?,
                options,
            )
            .await
            {
                Ok(_) => {
                    if recent.len() >= RECENT_CAP {
                        recent.remove(0);
                    }
                    recent.push(id);
                    Ok(Outcome::Done)
                }
                Err(LedgerError::Busy) => Ok(Outcome::Busy),
                Err(error) => Err(Box::new(error)),
            }
        }
        OpKind::Reversal => {
            // The worker only picks Reversal when it has a payment to undo.
            let original = recent
                .pop()
                .ok_or("reversal chosen with no payment to reverse")?;
            let uuid = Uuid::now_v7();
            // `booking_error` is a reversal reason code (REASON_CODES); the
            // engine rejects a code that is not valid for a reversal.
            let authorization = Authorization {
                reason: ReasonCode::new("booking_error")?,
                requested_by: ActorId::new("bench:worker")?,
                approved_by: None,
            };
            let req = request(
                EntryId::from_uuid(uuid)?,
                &format!("rev-{uuid}"),
                EntryDraft::default(),
            )?
            .authorized(authorization);
            match reverse_entry_with(&mut conn, original, req, options).await {
                Ok(_) => Ok(Outcome::Done),
                Err(LedgerError::Busy) => Ok(Outcome::Busy),
                Err(error) => Err(Box::new(error)),
            }
        }
        OpKind::Hold => {
            // Each hold needs its own escrow account: the engine requires the
            // held account to be pristine (no prior activity), unused by any
            // other hold, and of the same type as the source. A fresh
            // sub-account under the customer-wallet control (2010, liability)
            // meets all three, so no chart change is needed.
            let escrow_uuid = Uuid::now_v7();
            let escrow: AccountId = escrow_uuid.to_string().parse()?;
            let mut store = PgStore::new(pool.clone(), client()?);
            // Opening the escrow account posts an opening entry, which takes the
            // chain-head lock and so can come back Busy under contention. Count it
            // as a busy like every other write here; a bare `?` would abort the
            // whole run on one transient conflict.
            match store
                .open_account(
                    escrow,
                    chart,
                    &format!("2010:cust-e{}", escrow_uuid.simple()),
                )
                .await
            {
                Ok(_) => {}
                Err(LedgerError::Busy) => return Ok(Outcome::Busy),
                Err(error) => return Err(Box::new(error)),
            }
            let hold = HoldId::from_uuid(Uuid::now_v7())?;
            let amount = PositiveAmount::new(etb(op.amount))?;
            let place = PlaceHold {
                hold,
                account: wallet(op.payer)?,
                held: escrow,
                amount,
                // Ledger time, not wall clock; far enough ahead that the
                // capture below is always within the hold's life.
                expires_at: Timestamp::from_micros(1_000_000_000_000),
            };
            let place_req = HoldRequest {
                entry_id: EntryId::from_uuid(Uuid::now_v7())?,
                client_id: client()?,
                idempotency_key: IdempotencyKey::new(format!("hp-{escrow_uuid}"))?,
            };
            match place_hold(&mut conn, &place_req, place, options).await {
                Ok(_) => {}
                Err(LedgerError::Busy) => return Ok(Outcome::Busy),
                Err(error) => return Err(Box::new(error)),
            }
            // Capture to the merchant, or release back to the wallet.
            let end_uuid = Uuid::now_v7();
            let end_req = HoldRequest {
                entry_id: EntryId::from_uuid(end_uuid)?,
                client_id: client()?,
                idempotency_key: IdempotencyKey::new(format!("he-{end_uuid}"))?,
            };
            let ended = if op.amount % 2 == 0 {
                let capture = CaptureHold {
                    hold,
                    destination: merchant(op.merchant)?,
                    amount,
                    now: Timestamp::from_micros(2),
                };
                capture_hold(&mut conn, &end_req, capture, options)
                    .await
                    .map(|_| ())
            } else {
                release_hold(&mut conn, &end_req, hold, options)
                    .await
                    .map(|_| ())
            };
            match ended {
                Ok(()) => Ok(Outcome::Done),
                Err(LedgerError::Busy) => Ok(Outcome::Busy),
                Err(error) => Err(Box::new(error)),
            }
        }
        OpKind::Read => {
            get_account(&mut conn, merchant(op.merchant)?).await?;
            Ok(Outcome::Done)
        }
    }
}

#[derive(Default)]
struct Sample {
    /// Latencies of completed operations, in microseconds, by kind.
    latencies: BTreeMap<OpKind, Vec<u64>>,
    busy: u64,
    errors: u64,
    error_kinds: BTreeMap<String, u64>,
}

async fn worker(
    pool: PgPool,
    chart: Arc<Chart>,
    config: Arc<Config>,
    workload: Arc<Workload>,
    id: u64,
    window: Window,
    stats: Arc<RetryStats>,
) -> Result<Sample> {
    let mut rng = Rng(id.wrapping_mul(0x2545_f491_4f6c_dd1d) ^ 0x6d65_7a67_6562);
    let options = PostOptions {
        stats: Some(stats),
        signer: Some(signer()),
        ..PostOptions::default()
    };
    let interval = config
        .rate
        .map(|rate| Duration::from_secs_f64(config.workers as f64 / rate as f64));
    let offset = interval
        .map(|i| i.mul_f64(id as f64 / config.workers as f64))
        .unwrap_or_default();
    let mut sample = Sample::default();
    let mut recent: Vec<EntryId> = Vec::new();
    let mut n: u32 = 0;
    loop {
        let due = match interval {
            Some(interval) => window.start + offset + interval * n,
            None => Instant::now(),
        };
        if due >= window.end {
            break;
        }
        if interval.is_some() {
            tokio::time::sleep_until(due.into()).await;
        }
        n += 1;
        let op = workload.next(&mut rng);
        // A reversal needs an earlier payment; if there is none, pay instead,
        // so the load does not stall while a worker warms up.
        let kind = match op.kind {
            OpKind::Reversal if recent.is_empty() => OpKind::Payment,
            kind => kind,
        };
        let outcome = execute(&pool, &chart, &options, op, kind, &mut recent).await;
        let latency = due.elapsed();
        let measured = due >= window.measure_from;
        match outcome {
            Ok(Outcome::Done) if measured => {
                sample
                    .latencies
                    .entry(kind)
                    .or_default()
                    .push(u64::try_from(latency.as_micros())?);
            }
            Ok(Outcome::Done) => {}
            Ok(Outcome::Busy) => {
                if measured {
                    sample.busy += 1;
                }
            }
            Err(error) => {
                sample.errors += 1;
                *sample.error_kinds.entry(error.to_string()).or_default() += 1;
            }
        }
    }
    Ok(sample)
}

/// p50, p90, p99, p99.9 and max of a sorted slice, in microseconds.
fn percentiles(sorted: &[u64]) -> [u64; 5] {
    [
        percentile(sorted, 50.0),
        percentile(sorted, 90.0),
        percentile(sorted, 99.0),
        percentile(sorted, 99.9),
        sorted.last().copied().unwrap_or_default(),
    ]
}

struct KindStat {
    count: u64,
    latency: [u64; 5],
}

struct RealisticResult {
    per_kind: BTreeMap<OpKind, KindStat>,
    ops: u64,
    per_second: f64,
    busy: u64,
    errors: u64,
    deadlock_retries: u64,
}

async fn top_statements(conn: &mut PgConnection) -> Result<()> {
    let rows: Vec<(i64, f64, f64, String)> = sqlx::query_as(
        "SELECT calls, total_exec_time, mean_exec_time,
                left(regexp_replace(query, '\\s+', ' ', 'g'), 100)
         FROM pg_stat_statements
         WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
         ORDER BY total_exec_time DESC
         LIMIT 8",
    )
    .fetch_all(&mut *conn)
    .await?;
    println!("    statements by total time (measured window):");
    for (calls, total, mean, query) in rows {
        println!("      {total:>9.0} ms  {calls:>8} calls  {mean:>7.3} ms each  {query}");
    }
    Ok(())
}

/// One run of the realistic workload, in a database of its own.
async fn run_one(config: &Arc<Config>, workload: &Arc<Workload>) -> Result<RealisticResult> {
    let admin: PgConnectOptions = config.database_url.parse()?;
    let database = format!("mezgeb_bench_{}", std::process::id());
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
        // A hold op opens a fresh escrow account while holding its own
        // connection, so a worker may need two at once: size the pool for it.
        let pool = PgPoolOptions::new()
            .max_connections(u32::try_from((config.workers * 2).max(SETUP_TASKS))?)
            .connect_with(role(&admin, &database, "mezgeb_app"))
            .await?;
        signer().register(&mut *pool.acquire().await?).await?;
        let chart = Arc::new(Chart::from_toml(CHART)?);
        setup(&pool, &chart, config.wallets, config.merchants).await?;

        let mut statements = None;
        if config.statements {
            let mut conn = PgConnection::connect_with(&admin.clone().database(&database)).await?;
            match conn
                .execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
                .await
            {
                Ok(_) => statements = Some(conn),
                Err(error) => println!("    pg_stat_statements is not available: {error}"),
            }
        }

        let stats = Arc::new(RetryStats::default());
        let start = Instant::now();
        let measure_from = start + Duration::from_secs(config.warmup);
        let window = Window {
            start,
            measure_from,
            end: measure_from + Duration::from_secs(config.seconds),
        };
        let tasks: Vec<_> = (0..config.workers)
            .map(|id| {
                tokio::spawn(worker(
                    pool.clone(),
                    Arc::clone(&chart),
                    Arc::clone(config),
                    Arc::clone(workload),
                    id,
                    window,
                    Arc::clone(&stats),
                ))
            })
            .collect();
        if let Some(conn) = statements.as_mut() {
            tokio::time::sleep_until(measure_from.into()).await;
            conn.execute("SELECT pg_stat_statements_reset()").await?;
        }

        let mut by_kind: BTreeMap<OpKind, Vec<u64>> = BTreeMap::new();
        let mut busy = 0;
        let mut errors = 0;
        let mut error_kinds: BTreeMap<String, u64> = BTreeMap::new();
        for task in tasks {
            let sample = task.await??;
            for (kind, latencies) in sample.latencies {
                by_kind.entry(kind).or_default().extend(latencies);
            }
            busy += sample.busy;
            errors += sample.errors;
            for (kind, n) in sample.error_kinds {
                *error_kinds.entry(kind).or_default() += n;
            }
        }
        for (kind, n) in &error_kinds {
            println!("    {n} errors: {kind}");
        }
        if let Some(mut conn) = statements {
            top_statements(&mut conn).await?;
            conn.close().await?;
        }
        pool.close().await;

        let mut verifier =
            PgConnection::connect_with(&role(&admin, &database, "mezgeb_verifier")).await?;
        let options = VerifyOptions {
            scope: Scope::Full,
            settle: Duration::ZERO,
            record: true,
        };
        let verification = verify(&mut verifier, &options).await?;
        verifier.close().await?;
        if !verification.is_clean() {
            return Err(format!("verification is not clean:\n{verification}").into());
        }

        let mut per_kind = BTreeMap::new();
        let mut ops = 0;
        for (kind, mut latencies) in by_kind {
            latencies.sort_unstable();
            let count = latencies.len() as u64;
            ops += count;
            per_kind.insert(
                kind,
                KindStat {
                    count,
                    latency: percentiles(&latencies),
                },
            );
        }
        Ok(RealisticResult {
            per_kind,
            ops,
            per_second: ops as f64 / config.seconds as f64,
            busy,
            errors,
            deadlock_retries: stats.deadlock_retries(),
        })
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
    result
}

fn spread(rates: &[f64]) -> f64 {
    let max = rates.iter().copied().fold(f64::MIN, f64::max);
    let min = rates.iter().copied().fold(f64::MAX, f64::min);
    let mean = rates.iter().sum::<f64>() / rates.len().max(1) as f64;
    if mean == 0.0 {
        0.0
    } else {
        (max - min) / mean * 100.0
    }
}

pub(crate) async fn run(config: Config) -> Result<bool> {
    let mix = Mix::parse(&config.mix)?;
    let workload = Arc::new(Workload::new(
        config.wallets,
        config.merchants,
        config.zipf,
        mix,
    )?);
    let config = Arc::new(config);

    let mut admin = PgConnection::connect(&config.database_url).await?;
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&mut admin)
        .await?;
    admin.close().await?;
    let mode = match config.rate {
        Some(rate) => format!("open loop at {rate} ops/s"),
        None => "closed loop".to_owned(),
    };
    println!(
        "realistic workload · PostgreSQL {version} · {} workers · {mode} · {} s warm-up + \
         {} s measured · {} wallets · {} merchants · Zipf {} · mix {} · {} runs",
        config.workers,
        config.warmup,
        config.seconds,
        config.wallets,
        config.merchants,
        config.zipf,
        config.mix,
        config.runs,
    );

    let mut runs: Vec<RealisticResult> = Vec::new();
    for run in 1..=config.runs {
        let result = run_one(&config, &workload).await?;
        let payment_p99 = result
            .per_kind
            .get(&OpKind::Payment)
            .map(|s| ms(s.latency[2]))
            .unwrap_or_else(|| "-".to_owned());
        let read_p99 = result
            .per_kind
            .get(&OpKind::Read)
            .map(|s| ms(s.latency[2]))
            .unwrap_or_else(|| "-".to_owned());
        println!(
            "run {run}/{}: {} ops, {:.0}/s · payment p99 {payment_p99} · read p99 {read_p99} · \
             busy {} · errors {} · deadlock retries {} · verify clean",
            config.runs,
            result.ops,
            result.per_second,
            result.busy,
            result.errors,
            result.deadlock_retries,
        );
        runs.push(result);
    }

    // Per-kind summary, averaged over the runs.
    println!();
    println!("| Kind | Count/run (mean) | Ops/s (mean) | p50 | p99 | p99.9 |");
    println!("|---|---:|---:|---:|---:|---:|");
    for kind in OpKind::ALL {
        let present: Vec<&KindStat> = runs.iter().filter_map(|r| r.per_kind.get(&kind)).collect();
        if present.is_empty() {
            continue;
        }
        let count = present.iter().map(|s| s.count).sum::<u64>() as f64 / present.len() as f64;
        let per_second = count / config.seconds as f64;
        let avg = |i: usize| {
            present.iter().map(|s| s.latency[i] as f64).sum::<f64>() / present.len() as f64
        };
        println!(
            "| {} | {count:.0} | {per_second:.0} | {} | {} | {} |",
            kind.name(),
            ms(avg(0) as u64),
            ms(avg(2) as u64),
            ms(avg(3) as u64),
        );
    }

    let rates: Vec<f64> = runs.iter().map(|r| r.per_second).collect();
    let errors: u64 = runs.iter().map(|r| r.errors).sum();
    let spread = spread(&rates);
    let mean = rates.iter().sum::<f64>() / rates.len().max(1) as f64;
    println!();
    println!(
        "overall: {mean:.0} ops/s (mean of {} runs), spread {spread:.1}%, {errors} errors",
        config.runs
    );
    let ok = spread < 10.0 && errors == 0;
    if ok {
        println!("PASS: no errors other than Busy, verification clean, spread under 10%");
    } else {
        println!("FAIL: errors other than Busy, or a spread of 10% or more");
    }
    Ok(ok)
}
