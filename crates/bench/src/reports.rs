//! Reports-under-load regression (step 3.05 testing requirement §5).
//!
//! The requirement is: "running reports during load, posting p99 regression
//! stays within an agreed limit". That is a *comparison*, so this runner
//! measures the same posting workload twice on one database:
//!
//! 1. **Baseline** — the realistic workload alone, open loop at `--rate`.
//! 2. **Under reports** — the same workload, while `--reporters` tasks loop
//!    the whole report suite (trial balance, balance sheet, income statement,
//!    fee revenue, offline exposure) against the database through the
//!    `mezgeb_readonly` role, exactly as the API serves them (ADR-0025).
//!
//! It then compares the posting p99 of the two phases and judges the
//! regression against [`MAX_P99_REGRESSION_PCT`]. Reports take no row locks,
//! so they compete with postings only for CPU, I/O and buffer cache; a
//! healthy read path keeps the regression small.
//!
//! "Posting p99" is the p99 of the write operations (payment, hold, reversal);
//! read operations in the mix run but are not timed as postings. The second
//! phase runs on the larger database the first phase leaves behind, so the
//! reports it races against are, if anything, heavier — a conservative test.
//!
//! On the current dev box the sustainable rate is well below the T1 target, so
//! a run here is **engineering validation of the harness**, not an acceptance
//! run; the binding §5 measurement at T1 belongs on reference hardware, like
//! the baseline-v2 and the 3.01 soak. See `docs/perf/3.05-reports-under-load.md`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mezgeb_core::{Chart, EntryId, Timestamp};
use mezgeb_engine::{
    AsOf, FeeWindow, MIGRATOR, PostOptions, RetryStats, Scope, VerifyOptions, balance_sheet,
    fee_revenue, income_statement, offline_exposure, trial_balance, verify,
};
use serde::Serialize;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection, PgPool};

use crate::realistic::{Outcome, execute, setup};
use crate::workload::{Mix, OpKind, Workload};
use crate::{CHART, Config, Error, Result, Rng, SETUP_TASKS, Window, percentile, role, signer};

/// Posting p99 while reports run may exceed the no-reports baseline by at most
/// this. The agreed §5 ceiling: reports run on the primary under
/// `mezgeb_readonly` and take no row locks (MVCC), so they add only CPU, I/O
/// and buffer-cache pressure, which a read-mostly report suite should keep
/// modest. The tolerance also absorbs ordinary run-to-run noise; the binding
/// figure is set on reference hardware.
const MAX_P99_REGRESSION_PCT: f64 = 25.0;

#[derive(Default)]
struct PostingSample {
    /// Latencies of the write operations (payment, hold, reversal), in micros.
    latencies: Vec<u64>,
    busy: u64,
    errors: u64,
    error_kinds: BTreeMap<String, u64>,
}

/// One posting worker: the realistic workload open loop, timing every write.
#[allow(clippy::too_many_arguments)]
async fn poster(
    pool: PgPool,
    chart: Arc<Chart>,
    config: Arc<Config>,
    workload: Arc<Workload>,
    id: u64,
    window: Window,
    stats: Arc<RetryStats>,
) -> Result<PostingSample> {
    let mut rng = Rng(id.wrapping_mul(0x2545_f491_4f6c_dd1d) ^ 0x6d65_7a67_6562);
    let options = PostOptions {
        stats: Some(stats),
        signer: Some(signer()),
        ..PostOptions::default()
    };
    let rate = config.rate.unwrap_or(1);
    let interval = Duration::from_secs_f64(config.workers as f64 / rate as f64);
    let offset = interval.mul_f64(id as f64 / config.workers as f64);

    let mut sample = PostingSample::default();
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
        match outcome {
            // Reads are not postings: they run as load but are not timed here.
            Ok(Outcome::Done) if kind != OpKind::Read => {
                sample.latencies.push(u64::try_from(latency.as_micros())?);
            }
            Ok(Outcome::Done) => {}
            // A write refused Busy waited out the lock timeout: counted, not failed.
            Ok(Outcome::Busy) => sample.busy += 1,
            Err(error) => {
                sample.errors += 1;
                *sample.error_kinds.entry(error.to_string()).or_default() += 1;
            }
        }
    }
    Ok(sample)
}

#[derive(Default)]
struct ReportSample {
    suites: u64,
    /// Latency of one full report suite, in micros.
    latencies: Vec<u64>,
    errors: u64,
}

/// One reporter: runs the whole report suite through `mezgeb_readonly` at a
/// fixed cadence (`--report-interval`) until the window closes, timing each
/// full pass. A cadence models how reports are actually run — periodically,
/// not in a tight loop; if a suite outlasts the interval the passes simply
/// run back to back, which is the saturated case.
async fn reporter(
    pool: PgPool,
    config: Arc<Config>,
    id: u64,
    window: Window,
) -> Result<ReportSample> {
    let mut sample = ReportSample::default();
    let inception = AsOf::Time(Timestamp::from_micros(0));
    let interval = Duration::from_secs_f64(config.report_interval_secs.max(0.0));
    // Stagger the reporters across the interval so they do not all fire at once.
    let offset = if config.reporters > 0 {
        interval.mul_f64(id as f64 / config.reporters as f64)
    } else {
        Duration::ZERO
    };
    let mut n: u32 = 0;
    loop {
        let due = window.start + offset + interval * n;
        if due >= window.end {
            break;
        }
        tokio::time::sleep_until(due.into()).await;
        n += 1;
        let at = Instant::now();
        let suite = async {
            let mut conn = pool.acquire().await?;
            trial_balance(&mut conn, AsOf::Now).await?;
            balance_sheet(&mut conn, AsOf::Now).await?;
            income_statement(&mut conn, inception, AsOf::Now).await?;
            fee_revenue(&mut conn, FeeWindow::AllTime).await?;
            offline_exposure(&mut conn).await?;
            Ok::<(), Error>(())
        }
        .await;
        let elapsed = at.elapsed();
        match suite {
            Ok(()) if at >= window.measure_from => {
                sample.latencies.push(u64::try_from(elapsed.as_micros())?);
                sample.suites += 1;
            }
            Ok(()) => {}
            Err(_) => sample.errors += 1,
        }
    }
    Ok(sample)
}

/// p50, p90, p99, p99.9 and max of a latency sample, in milliseconds.
fn lat5_ms(latencies: &mut [u64]) -> [f64; 5] {
    latencies.sort_unstable();
    let at = |p: f64| percentile(latencies, p) as f64 / 1_000.0;
    [
        at(50.0),
        at(90.0),
        at(99.0),
        at(99.9),
        latencies.last().copied().unwrap_or(0) as f64 / 1_000.0,
    ]
}

#[derive(Serialize)]
struct Phase {
    postings: u64,
    per_second: f64,
    p50_ms: f64,
    p90_ms: f64,
    p99_ms: f64,
    p99_9_ms: f64,
    max_ms: f64,
    busy: u64,
    errors: u64,
}

/// Runs one measured window of posters, optionally with `reporters` reporters
/// against `readonly`. Returns the phase's posting figures and, when reports
/// ran, their suite count and p99 in milliseconds.
#[allow(clippy::too_many_arguments)]
async fn measure(
    pool: &PgPool,
    readonly: Option<&PgPool>,
    chart: &Arc<Chart>,
    config: &Arc<Config>,
    workload: &Arc<Workload>,
    stats: &Arc<RetryStats>,
    reporters: u64,
) -> Result<(Phase, Option<(u64, f64)>)> {
    let start = Instant::now();
    let measure_from = start + Duration::from_secs(config.warmup);
    let window = Window {
        start,
        measure_from,
        end: measure_from + Duration::from_secs(config.seconds),
    };

    let report_tasks: Vec<_> = match readonly {
        Some(ro) if reporters > 0 => (0..reporters)
            .map(|id| tokio::spawn(reporter(ro.clone(), Arc::clone(config), id, window)))
            .collect(),
        _ => Vec::new(),
    };
    let post_tasks: Vec<_> = (0..config.workers)
        .map(|id| {
            tokio::spawn(poster(
                pool.clone(),
                Arc::clone(chart),
                Arc::clone(config),
                Arc::clone(workload),
                id,
                window,
                Arc::clone(stats),
            ))
        })
        .collect();

    let mut latencies = Vec::new();
    let mut busy = 0;
    let mut errors = 0;
    let mut error_kinds: BTreeMap<String, u64> = BTreeMap::new();
    for task in post_tasks {
        let sample = task.await??;
        latencies.extend(sample.latencies);
        busy += sample.busy;
        errors += sample.errors;
        for (kind, n) in sample.error_kinds {
            *error_kinds.entry(kind).or_default() += n;
        }
    }
    let mut report_suites = 0;
    let mut report_latencies = Vec::new();
    let mut report_errors = 0;
    for task in report_tasks {
        let sample = task.await??;
        report_suites += sample.suites;
        report_latencies.extend(sample.latencies);
        report_errors += sample.errors;
    }
    for (kind, n) in &error_kinds {
        println!("    {n} posting errors: {kind}");
    }
    if report_errors > 0 {
        println!("    {report_errors} report errors");
        errors += report_errors;
    }

    let postings = latencies.len() as u64;
    let [p50, p90, p99, p99_9, max] = lat5_ms(&mut latencies);
    let phase = Phase {
        postings,
        per_second: postings as f64 / config.seconds as f64,
        p50_ms: p50,
        p90_ms: p90,
        p99_ms: p99,
        p99_9_ms: p99_9,
        max_ms: max,
        busy,
        errors,
    };
    let reports = if report_suites > 0 || !report_latencies.is_empty() {
        let p99 = lat5_ms(&mut report_latencies)[2];
        Some((report_suites, p99))
    } else {
        None
    };
    Ok((phase, reports))
}

#[derive(Serialize)]
struct Verdict {
    p99_regression_pct: f64,
    limit_pct: f64,
    regression_ok: bool,
    errors: u64,
    pass: bool,
    notes: Vec<String>,
}

#[derive(Serialize)]
struct ReportsReport {
    test: &'static str,
    started_unix: u64,
    server_version: String,
    workers: u64,
    rate: u64,
    reporters: u64,
    report_interval_secs: f64,
    wallets: u64,
    merchants: u64,
    zipf: f64,
    mix: String,
    warmup_secs: u64,
    measured_secs: u64,
    baseline: Phase,
    under_reports: Phase,
    report_suites: u64,
    report_suite_p99_ms: f64,
    verdict: Verdict,
}

pub(crate) async fn run(config: Config) -> Result<bool> {
    let mix = Mix::parse(&config.mix)?;
    let workload = Arc::new(Workload::new(
        config.wallets,
        config.merchants,
        config.zipf,
        mix,
    )?);
    let rate = config
        .rate
        .ok_or("reports-under-load needs --rate (it runs open loop)")?;
    let reporters = config.reporters;
    let config = Arc::new(config);

    let admin: PgConnectOptions = config.database_url.parse()?;
    let mut probe = PgConnection::connect_with(&admin).await?;
    let server_version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&mut probe)
        .await?;
    probe.close().await?;

    println!(
        "reports-under-load · PostgreSQL {server_version} · {} workers · open loop at {rate} ops/s \
         · {reporters} reporters every {}s · {} s warm-up + {} s measured per phase · {} wallets · \
         {} merchants · Zipf {} · mix {}",
        config.workers,
        config.report_interval_secs,
        config.warmup,
        config.seconds,
        config.wallets,
        config.merchants,
        config.zipf,
        config.mix,
    );

    let database = format!("mezgeb_reports_{}", std::process::id());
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
        let readonly = PgPoolOptions::new()
            .max_connections(u32::try_from(reporters.max(1))?)
            .connect_with(role(&admin, &database, "mezgeb_readonly"))
            .await?;

        let stats = Arc::new(RetryStats::default());
        println!("  phase 1/2: baseline (postings only)");
        let (baseline, _) = measure(&pool, None, &chart, &config, &workload, &stats, 0).await?;
        println!(
            "    {} postings, p99 {:.1} ms",
            baseline.postings, baseline.p99_ms
        );
        println!("  phase 2/2: under reports ({reporters} reporters)");
        let (under_reports, reports) = measure(
            &pool,
            Some(&readonly),
            &chart,
            &config,
            &workload,
            &stats,
            reporters,
        )
        .await?;
        let (report_suites, report_p99) = reports.unwrap_or((0, 0.0));
        println!(
            "    {} postings, p99 {:.1} ms · {report_suites} report suites, suite p99 {report_p99:.1} ms",
            under_reports.postings, under_reports.p99_ms
        );
        readonly.close().await;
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

        let verdict = judge(&baseline, &under_reports, report_suites);
        let report = ReportsReport {
            test: "reports-under-load",
            started_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            server_version: server_version.clone(),
            workers: config.workers,
            rate,
            reporters,
            report_interval_secs: config.report_interval_secs,
            wallets: config.wallets,
            merchants: config.merchants,
            zipf: config.zipf,
            mix: config.mix.clone(),
            warmup_secs: config.warmup,
            measured_secs: config.seconds,
            baseline,
            under_reports,
            report_suites,
            report_suite_p99_ms: report_p99,
            verdict,
        };
        Ok::<ReportsReport, Error>(report)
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
        println!("wrote the reports-under-load summary to {path}");
    }
    Ok(report.verdict.pass)
}

fn judge(baseline: &Phase, under_reports: &Phase, report_suites: u64) -> Verdict {
    let mut notes = Vec::new();
    let regression_pct = if baseline.p99_ms > 0.0 {
        (under_reports.p99_ms - baseline.p99_ms) / baseline.p99_ms * 100.0
    } else {
        notes.push(
            "no baseline latency: cannot judge regression (run longer or at a lower rate)".into(),
        );
        f64::INFINITY
    };
    let regression_ok = baseline.p99_ms > 0.0 && regression_pct <= MAX_P99_REGRESSION_PCT;
    if report_suites == 0 {
        notes.push(
            "no report suites completed in the measured window: the reporters did not run (check \
             --reporters and that the window is long enough)"
                .into(),
        );
    }
    if baseline.postings < 100 || under_reports.postings < 100 {
        notes.push(
            "fewer than 100 postings in a phase: the p99 is noisy; raise --rate or --seconds"
                .into(),
        );
    }
    let errors = baseline.errors + under_reports.errors;
    let pass = regression_ok && report_suites > 0 && errors == 0;
    Verdict {
        p99_regression_pct: regression_pct,
        limit_pct: MAX_P99_REGRESSION_PCT,
        regression_ok,
        errors,
        pass,
        notes,
    }
}

fn report_to_stdout(report: &ReportsReport) {
    let row = |name: &str, p: &Phase| {
        println!(
            "| {name} | {} | {:.0} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {} | {} |",
            p.postings,
            p.per_second,
            p.p50_ms,
            p.p90_ms,
            p.p99_ms,
            p.p99_9_ms,
            p.max_ms,
            p.busy,
            p.errors,
        );
    };
    println!();
    println!("| phase | postings | post/s | p50 | p90 | p99 | p99.9 | max (ms) | busy | errors |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    row("baseline", &report.baseline);
    row("under reports", &report.under_reports);
    println!();
    println!(
        "report suites completed: {} (suite p99 {:.1} ms)",
        report.report_suites, report.report_suite_p99_ms
    );
    let v = &report.verdict;
    println!(
        "posting p99 regression: {:.1}% (baseline {:.1} ms -> under reports {:.1} ms), limit {:.0}% — {}",
        v.p99_regression_pct,
        report.baseline.p99_ms,
        report.under_reports.p99_ms,
        v.limit_pct,
        if v.regression_ok { "ok" } else { "REGRESSION" },
    );
    for note in &v.notes {
        println!("note: {note}");
    }
    println!();
    if v.pass {
        println!("PASS: posting p99 regression within the agreed limit, reports ran, no errors");
    } else {
        println!("FAIL: regression over the limit, reports did not run, or errors (see above)");
    }
}
