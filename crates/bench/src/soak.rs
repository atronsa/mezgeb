//! The soak test (step 3.01 testing requirement §5).
//!
//! A soak is not a capacity run: it holds a **fixed, sustainable rate** for a
//! long time and asks a different question — does the system *stay* healthy?
//! The testing requirement is "a 1-hour soak with no latency drift and no
//! growth in connections or memory". That cannot be read off a single
//! end-of-run percentile; it needs a **time series**. So this runner drives the
//! realistic workload open loop (`--rate`) and records, for each `--bucket-secs`
//! interval: throughput, latency percentiles per operation kind, and the number
//! of PostgreSQL connections sampled from `pg_stat_activity`. It then judges
//! **latency drift** (last third of the run vs. the first third) and
//! **connection growth** (last sample vs. first), and writes the whole series
//! as JSON (`--metrics-out`) for the dashboard in `tools/soak-dashboard/`.
//!
//! Server **memory** is deliberately not sampled here: it is a property of the
//! host, not reachable portably over SQL. The companion sampler
//! `scripts/soak-sample.sh` records it (via `docker stats`, or `ps` on a bare
//! host) at the same cadence into a CSV the dashboard overlays. Keeping the
//! Rust harness free of host tooling is what lets it run unchanged on the dev
//! box and on reference hardware.
//!
//! This reuses the realistic workload's `setup` and `execute`, so the soak
//! exercises exactly the same code paths as the capacity benchmark — only the
//! load shape (sustained, not saturating) and the reporting (over time) differ.
//!
//! On the current dev box the sustainable rate is well below the T1 target, so
//! a soak here is **engineering validation of the harness**, not an acceptance
//! run; the 1-hour acceptance soak at T1 belongs on reference hardware, like
//! the official baseline-v2. See `docs/perf/3.01-acceptance-status.md`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mezgeb_core::{Chart, EntryId};
use mezgeb_engine::{MIGRATOR, PostOptions, RetryStats, Scope, VerifyOptions, verify};
use serde::Serialize;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection, PgPool};

use crate::realistic::{Outcome, execute, setup};
use crate::workload::{Mix, OpKind, Workload};
use crate::{CHART, Config, Error, Result, Rng, SETUP_TASKS, Window, percentile, role, signer};

/// Latency drift is a failure when the last third's p99 exceeds the first
/// third's by more than this. A soak at a sustainable rate should be flat; the
/// tolerance absorbs ordinary run-to-run noise without hiding a real trend.
const MAX_LATENCY_DRIFT_PCT: f64 = 20.0;

/// Connections may wobble by this many around the pooled steady state (the
/// sampler's own connection, a backend being recycled) without counting as
/// growth. A real leak grows without bound and clears this easily.
const MAX_CONNECTION_GROWTH: i64 = 2;

/// Latencies, in microseconds, bucketed by operation kind, for one interval.
#[derive(Default)]
struct BucketAccum {
    by_kind: BTreeMap<OpKind, Vec<u64>>,
    busy: u64,
    errors: u64,
    error_kinds: BTreeMap<String, u64>,
}

/// One worker's samples: a `BucketAccum` per interval of the measured window.
struct WorkerSamples {
    buckets: Vec<BucketAccum>,
}

#[allow(clippy::too_many_arguments)]
async fn worker(
    pool: PgPool,
    chart: Arc<Chart>,
    config: Arc<Config>,
    workload: Arc<Workload>,
    id: u64,
    window: Window,
    bucket_secs: u64,
    num_buckets: usize,
    stats: Arc<RetryStats>,
) -> Result<WorkerSamples> {
    let mut rng = Rng(id.wrapping_mul(0x2545_f491_4f6c_dd1d) ^ 0x6d65_7a67_6562);
    let options = PostOptions {
        stats: Some(stats),
        signer: Some(signer()),
        ..PostOptions::default()
    };
    // A soak always runs open loop, so `rate` is set (validated in `parse`).
    let rate = config.rate.unwrap_or(1);
    let interval = Duration::from_secs_f64(config.workers as f64 / rate as f64);
    let offset = interval.mul_f64(id as f64 / config.workers as f64);

    let mut buckets: Vec<BucketAccum> = Vec::with_capacity(num_buckets);
    buckets.resize_with(num_buckets, BucketAccum::default);
    let mut recent: Vec<EntryId> = Vec::new();
    let mut n: u32 = 0;
    loop {
        let due = window.start + offset + interval * n;
        if due >= window.end {
            break;
        }
        tokio::time::sleep_until(due.into()).await;
        n += 1;
        let op = workload.next(&mut rng);
        // A reversal needs an earlier payment; if there is none, pay instead.
        let kind = match op.kind {
            OpKind::Reversal if recent.is_empty() => OpKind::Payment,
            kind => kind,
        };
        let outcome = execute(&pool, &chart, &options, op, kind, &mut recent).await;
        let latency = due.elapsed();
        if due < window.measure_from {
            continue;
        }
        let bucket = ((due - window.measure_from).as_secs() / bucket_secs) as usize;
        let bucket = bucket.min(num_buckets - 1);
        let slot = &mut buckets[bucket];
        match outcome {
            Ok(Outcome::Done) => slot
                .by_kind
                .entry(kind)
                .or_default()
                .push(u64::try_from(latency.as_micros())?),
            Ok(Outcome::Busy) => slot.busy += 1,
            Err(error) => {
                slot.errors += 1;
                *slot.error_kinds.entry(error.to_string()).or_default() += 1;
            }
        }
    }
    Ok(WorkerSamples { buckets })
}

/// Connection counts sampled from `pg_stat_activity`, one per interval.
async fn sample_connections(
    admin: PgConnectOptions,
    database: String,
    window: Window,
    bucket_secs: u64,
    num_buckets: usize,
) -> Result<Vec<(i64, i64)>> {
    let mut conn = PgConnection::connect_with(&admin.database(&database)).await?;
    let mut samples = Vec::with_capacity(num_buckets);
    for i in 0..num_buckets {
        let at = window.measure_from + Duration::from_secs(bucket_secs * i as u64);
        tokio::time::sleep_until(at.into()).await;
        let row: (i64, i64) = sqlx::query_as(
            "SELECT count(*)::int8, count(*) FILTER (WHERE state = 'active')::int8 \
             FROM pg_stat_activity WHERE datname = current_database()",
        )
        .fetch_one(&mut conn)
        .await?;
        samples.push(row);
    }
    conn.close().await?;
    Ok(samples)
}

#[derive(Serialize)]
struct KindLatency {
    count: u64,
    p50_ms: f64,
    p90_ms: f64,
    p99_ms: f64,
    p99_9_ms: f64,
    max_ms: f64,
}

fn latency_of(sorted: &[u64]) -> KindLatency {
    let at = |p: f64| percentile(sorted, p) as f64 / 1_000.0;
    KindLatency {
        count: sorted.len() as u64,
        p50_ms: at(50.0),
        p90_ms: at(90.0),
        p99_ms: at(99.0),
        p99_9_ms: at(99.9),
        max_ms: sorted.last().copied().unwrap_or(0) as f64 / 1_000.0,
    }
}

#[derive(Serialize)]
struct BucketPoint {
    t_secs: u64,
    ops: u64,
    ops_per_sec: f64,
    busy: u64,
    errors: u64,
    connections_total: Option<i64>,
    connections_active: Option<i64>,
    /// Keyed by op-kind name, plus "all" for every kind merged.
    latency_ms: BTreeMap<String, KindLatency>,
}

#[derive(Serialize)]
struct Verdict {
    latency_drift_pct: f64,
    latency_drift_ok: bool,
    first_third_p99_ms: f64,
    last_third_p99_ms: f64,
    connection_first: Option<i64>,
    connection_last: Option<i64>,
    connection_growth: Option<i64>,
    connection_growth_ok: bool,
    errors: u64,
    pass: bool,
    notes: Vec<String>,
}

#[derive(Serialize)]
struct SoakReport {
    test: &'static str,
    started_unix: u64,
    server_version: String,
    workers: u64,
    rate: u64,
    wallets: u64,
    merchants: u64,
    zipf: f64,
    mix: String,
    warmup_secs: u64,
    measured_secs: u64,
    bucket_secs: u64,
    pool_max_connections: u32,
    buckets: Vec<BucketPoint>,
    verdict: Verdict,
}

/// Merges the workers' per-bucket samples into one `BucketPoint` per interval.
fn fold_buckets(
    worker_samples: Vec<WorkerSamples>,
    connections: &[(i64, i64)],
    bucket_secs: u64,
    num_buckets: usize,
) -> (Vec<BucketPoint>, u64) {
    let mut merged: Vec<BTreeMap<OpKind, Vec<u64>>> = Vec::with_capacity(num_buckets);
    merged.resize_with(num_buckets, BTreeMap::new);
    let mut busy = vec![0u64; num_buckets];
    let mut errors = vec![0u64; num_buckets];
    for ws in worker_samples {
        for (b, accum) in ws.buckets.into_iter().enumerate() {
            busy[b] += accum.busy;
            errors[b] += accum.errors;
            for (kind, lat) in accum.by_kind {
                merged[b].entry(kind).or_default().extend(lat);
            }
        }
    }
    let mut total_errors = 0;
    let mut points = Vec::with_capacity(num_buckets);
    for (b, by_kind) in merged.into_iter().enumerate() {
        let mut latency_ms = BTreeMap::new();
        let mut all: Vec<u64> = Vec::new();
        let mut ops = 0u64;
        for (kind, mut lat) in by_kind {
            lat.sort_unstable();
            ops += lat.len() as u64;
            all.extend(&lat);
            latency_ms.insert(kind.name().to_owned(), latency_of(&lat));
        }
        all.sort_unstable();
        latency_ms.insert("all".to_owned(), latency_of(&all));
        total_errors += errors[b];
        let (connections_total, connections_active) = match connections.get(b) {
            Some(&(t, a)) => (Some(t), Some(a)),
            None => (None, None),
        };
        points.push(BucketPoint {
            t_secs: bucket_secs * b as u64,
            ops,
            ops_per_sec: ops as f64 / bucket_secs as f64,
            busy: busy[b],
            errors: errors[b],
            connections_total,
            connections_active,
            latency_ms,
        });
    }
    (points, total_errors)
}

/// The mean of the "all" p99 over the buckets in `range` that saw traffic.
fn mean_p99(points: &[BucketPoint]) -> f64 {
    let vals: Vec<f64> = points
        .iter()
        .filter(|p| p.ops > 0)
        .filter_map(|p| p.latency_ms.get("all").map(|l| l.p99_ms))
        .collect();
    if vals.is_empty() {
        return 0.0;
    }
    vals.iter().sum::<f64>() / vals.len() as f64
}

fn judge(points: &[BucketPoint], connections: &[(i64, i64)], errors: u64) -> Verdict {
    let mut notes = Vec::new();
    // Latency drift: first third of the run vs. the last third.
    let third = (points.len() / 3).max(1);
    let first = mean_p99(&points[..third]);
    let last = mean_p99(&points[points.len().saturating_sub(third)..]);
    let drift_pct = if first > 0.0 {
        (last - first) / first * 100.0
    } else {
        0.0
    };
    let latency_drift_ok = if first == 0.0 {
        notes
            .push("no measured latency: cannot judge drift (run longer or at a lower rate)".into());
        false
    } else {
        drift_pct <= MAX_LATENCY_DRIFT_PCT
    };

    // Connection growth: last sample vs. first.
    let connection_first = connections.first().map(|&(t, _)| t);
    let connection_last = connections.last().map(|&(t, _)| t);
    let connection_growth = match (connection_first, connection_last) {
        (Some(f), Some(l)) => Some(l - f),
        _ => None,
    };
    let connection_growth_ok = match connection_growth {
        Some(g) => g <= MAX_CONNECTION_GROWTH,
        None => {
            notes.push("no connection samples: cannot judge connection growth".into());
            false
        }
    };
    if points.len() < 3 {
        notes.push(
            "fewer than 3 buckets: drift is first-vs-last and weak; a real soak wants many buckets \
             (e.g. 60 one-minute buckets over an hour)"
                .into(),
        );
    }
    notes.push(
        "server memory is not sampled here; capture it with scripts/soak-sample.sh and read it on \
         the dashboard"
            .into(),
    );

    let pass = latency_drift_ok && connection_growth_ok && errors == 0;
    Verdict {
        latency_drift_pct: drift_pct,
        latency_drift_ok,
        first_third_p99_ms: first,
        last_third_p99_ms: last,
        connection_first,
        connection_last,
        connection_growth,
        connection_growth_ok,
        errors,
        pass,
        notes,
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
    let rate = config.rate.ok_or("a soak needs --rate")?;
    let num_buckets = usize::try_from(config.seconds.div_ceil(config.bucket_secs))?.max(1);
    let config = Arc::new(config);

    let admin: PgConnectOptions = config.database_url.parse()?;
    let mut probe = PgConnection::connect_with(&admin).await?;
    let server_version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&mut probe)
        .await?;
    probe.close().await?;

    println!(
        "soak · PostgreSQL {server_version} · {} workers · open loop at {rate} ops/s · {} s warm-up \
         + {} s measured · {} s buckets ({num_buckets}) · {} wallets · {} merchants · Zipf {} · \
         mix {}",
        config.workers,
        config.warmup,
        config.seconds,
        config.bucket_secs,
        config.wallets,
        config.merchants,
        config.zipf,
        config.mix,
    );

    let database = format!("mezgeb_soak_{}", std::process::id());
    let mut superuser = PgConnection::connect_with(&admin).await?;
    superuser
        .execute(sqlx::AssertSqlSafe(format!(
            "CREATE DATABASE {database} OWNER mezgeb_owner"
        )))
        .await?;

    let pool_max = u32::try_from((config.workers * 2).max(SETUP_TASKS))?;
    let result = async {
        let mut owner =
            PgConnection::connect_with(&role(&admin, &database, "mezgeb_owner")).await?;
        MIGRATOR.run(&mut owner).await?;
        owner.close().await?;
        let pool = PgPoolOptions::new()
            .max_connections(pool_max)
            .connect_with(role(&admin, &database, "mezgeb_app"))
            .await?;
        signer().register(&mut *pool.acquire().await?).await?;
        let chart = Arc::new(Chart::from_toml(CHART)?);
        setup(&pool, &chart, config.wallets, config.merchants).await?;

        let stats = Arc::new(RetryStats::default());
        let start = Instant::now();
        let measure_from = start + Duration::from_secs(config.warmup);
        let window = Window {
            start,
            measure_from,
            end: measure_from + Duration::from_secs(config.seconds),
        };
        let sampler = tokio::spawn(sample_connections(
            admin.clone(),
            database.clone(),
            window,
            config.bucket_secs,
            num_buckets,
        ));
        let tasks: Vec<_> = (0..config.workers)
            .map(|id| {
                tokio::spawn(worker(
                    pool.clone(),
                    Arc::clone(&chart),
                    Arc::clone(&config),
                    Arc::clone(&workload),
                    id,
                    window,
                    config.bucket_secs,
                    num_buckets,
                    Arc::clone(&stats),
                ))
            })
            .collect();

        let mut worker_samples = Vec::with_capacity(tasks.len());
        for task in tasks {
            worker_samples.push(task.await??);
        }
        let connections = sampler.await??;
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

        let (points, errors) = fold_buckets(
            worker_samples,
            &connections,
            config.bucket_secs,
            num_buckets,
        );
        let verdict = judge(&points, &connections, errors);
        let report = SoakReport {
            test: "soak",
            started_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            server_version: server_version.clone(),
            workers: config.workers,
            rate,
            wallets: config.wallets,
            merchants: config.merchants,
            zipf: config.zipf,
            mix: config.mix.clone(),
            warmup_secs: config.warmup,
            measured_secs: config.seconds,
            bucket_secs: config.bucket_secs,
            pool_max_connections: pool_max,
            buckets: points,
            verdict,
        };
        Ok::<SoakReport, Error>(report)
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
    let report = result?;

    report_to_stdout(&report);
    if let Some(path) = &config.metrics_out {
        std::fs::write(path, serde_json::to_string_pretty(&report)?)?;
        println!("wrote the soak time series to {path}");
    }
    Ok(report.verdict.pass)
}

fn report_to_stdout(report: &SoakReport) {
    println!();
    println!("| t (s) | ops/s | all p50 | all p99 | all p99.9 | conns | active | busy | errors |");
    println!("|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    for b in &report.buckets {
        let all = b.latency_ms.get("all");
        let fmt = |v: Option<f64>| {
            v.map(|x| format!("{x:.1} ms"))
                .unwrap_or_else(|| "-".into())
        };
        let conn = |v: Option<i64>| v.map(|x| x.to_string()).unwrap_or_else(|| "-".into());
        println!(
            "| {} | {:.0} | {} | {} | {} | {} | {} | {} | {} |",
            b.t_secs,
            b.ops_per_sec,
            fmt(all.map(|l| l.p50_ms)),
            fmt(all.map(|l| l.p99_ms)),
            fmt(all.map(|l| l.p99_9_ms)),
            conn(b.connections_total),
            conn(b.connections_active),
            b.busy,
            b.errors,
        );
    }
    let v = &report.verdict;
    println!();
    println!(
        "latency drift: {:.1}% (first third p99 {:.1} ms -> last third p99 {:.1} ms) — {}",
        v.latency_drift_pct,
        v.first_third_p99_ms,
        v.last_third_p99_ms,
        if v.latency_drift_ok { "ok" } else { "DRIFT" },
    );
    println!(
        "connections: {} -> {} (growth {}) — {}",
        v.connection_first
            .map(|x| x.to_string())
            .unwrap_or_else(|| "-".into()),
        v.connection_last
            .map(|x| x.to_string())
            .unwrap_or_else(|| "-".into()),
        v.connection_growth
            .map(|x| x.to_string())
            .unwrap_or_else(|| "-".into()),
        if v.connection_growth_ok {
            "ok"
        } else {
            "GROWTH"
        },
    );
    for note in &v.notes {
        println!("note: {note}");
    }
    println!();
    if v.pass {
        println!("PASS: no latency drift, no connection growth, no errors");
    } else {
        println!("FAIL: latency drift, connection growth, or errors (see above)");
    }
}
