//! The event-outbox chaos harness (step 3.06, ADR-0026, §7).
//!
//! Proves the acceptance criterion — under heavy concurrency, **no event is
//! lost**. It posts `--entries` entries across `--workers` workers, every one
//! debiting the bank and crediting a single hot account, into a fresh database.
//! That makes every posting contend on the same two account rows *and* the
//! hash-chain head — the serialization point the outbox cursor rides on — which
//! is the worst case for the cursor's commit-ordering guarantee.
//!
//! It then drains the whole event stream by cursor and checks, against the
//! journal, that:
//!   - every committed entry has exactly one event — none lost, none duplicated;
//!   - the cursor the API returns is strictly increasing (commit order);
//!   - the chain positions are the gap-free run `1..=N`.
//!
//! A crash *between commit and delivery* cannot lose an event by construction —
//! the event commits in the entry's own transaction — which the engine fault
//! tests (`crates/engine/tests/outbox.rs`) already demonstrate. This harness is
//! the concurrency-and-scale half of §7: at `--entries 1000000` it is the
//! million-event zero-loss run (its binding execution is on reference hardware).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use mezgeb_core::{Chart, Currency, EntryDraft, IdempotencyKey, Ledger, Money};
use mezgeb_engine::{MIGRATOR, PgStore, PostOptions, PostRequest, events_after, post_entry_with};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection};

use crate::{CHART, Config, Result, client, hot, role, uuid7};

const AMOUNT: i64 = 100;

/// Entry-id namespace, clear of the account ids and the other scenarios'.
const ENTRY_ID_BASE: u64 = 0x4_0000_0000;

/// Per-worker teller (asset) account ids, in their own namespace.
fn till(worker: u64) -> Result<mezgeb_core::AccountId> {
    Ok(uuid7(0x5_0000_0000 + worker).parse()?)
}

/// A database name about to be interpolated into `CREATE`/`DROP DATABASE`.
fn check_db_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(format!("--chaos-db {name:?} must be a plain identifier (letters, digits, _)").into())
    }
}

pub(crate) async fn run(config: Config) -> Result<bool> {
    check_db_name(&config.chaos_db)?;
    let entries = config.load_entries;
    let workers = config.workers.max(1);
    let database = config.chaos_db.clone();
    let admin: PgConnectOptions = config.database_url.parse()?;

    println!("outbox chaos: {entries} entries across {workers} workers into {database:?}");
    let overall = Instant::now();

    // A fresh database, migrated as the owner, so every entry is posted through
    // the engine (and so writes its event) and the counts are exact.
    let mut superuser = PgConnection::connect_with(&admin).await?;
    superuser
        .execute(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {database} WITH (FORCE)"
        )))
        .await?;
    superuser
        .execute(sqlx::AssertSqlSafe(format!(
            "CREATE DATABASE {database} OWNER mezgeb_owner"
        )))
        .await?;
    superuser.close().await?;
    let mut owner = PgConnection::connect_with(&role(&admin, &database, "mezgeb_owner")).await?;
    MIGRATOR.run(&mut owner).await?;
    owner.close().await?;

    // Open the bank and the one hot account, through the engine.
    let pool = PgPoolOptions::new()
        .max_connections(u32::try_from(workers).unwrap_or(32).clamp(1, 64))
        .connect_with(role(&admin, &database, "mezgeb_app"))
        .await?;
    let chart = Chart::from_toml(CHART)?;
    let mut store = PgStore::new(pool.clone(), client()?);
    store.open_account(hot()?, &chart, "2020:mer-hot").await?;
    // One teller (asset) account per worker to debit, so only the hot credit and
    // the chain head are contended — the hot aggregate ADR-0023 is about, which
    // is exactly what the outbox cursor must survive.
    for w in 0..workers {
        store
            .open_account(till(w)?, &chart, &format!("1020:till-{w}"))
            .await?;
    }

    // Post every entry, split across the workers. Each worker debits its own
    // teller and credits the shared hot account, so the workers serialise on the
    // hot row and the chain head — maximum stress on the cursor's ordering.
    let pool = Arc::new(pool);
    let posted = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicU64::new(0));
    let post_at = Instant::now();
    let mut tasks = Vec::with_capacity(usize::try_from(workers).unwrap_or(1));
    for w in 0..workers {
        let pool = Arc::clone(&pool);
        let posted = Arc::clone(&posted);
        let failed = Arc::clone(&failed);
        tasks.push(tokio::spawn(async move {
            let client = client()?;
            let mut conn = pool.acquire().await?;
            // Patient under the hot-row contention this harness creates, so a
            // post waits its turn instead of giving up: the subject is zero
            // loss, not throughput.
            let options = PostOptions {
                lock_timeout: std::time::Duration::from_secs(60),
                max_attempts: 1000,
                ..PostOptions::default()
            };
            let mut i = w;
            while i < entries {
                let id = uuid7(ENTRY_ID_BASE + i).parse()?;
                let draft = EntryDraft::default()
                    .debit(till(w)?, etb(AMOUNT))
                    .credit(hot()?, etb(AMOUNT));
                let key = IdempotencyKey::new(format!("chaos-{i}"))?;
                let request = PostRequest::new(id, client, key, draft);
                match post_entry_with(&mut conn, request, &options).await {
                    Ok(_) => {
                        posted.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => {
                        // Counted, not fatal: an uncommitted post simply has no
                        // event, which the zero-loss check accounts for. The
                        // first few are shown; the total is reported at the end.
                        if failed.fetch_add(1, Ordering::Relaxed) < 5 {
                            eprintln!("    post {i} failed: {e}");
                        }
                    }
                }
                i += workers;
            }
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        }));
    }
    for task in tasks {
        task.await
            .map_err(|e| format!("a worker panicked: {e}"))??;
    }
    let posted = posted.load(Ordering::Relaxed);
    let failed = failed.load(Ordering::Relaxed);
    println!(
        "    posted {posted} entries ({failed} failed) in {:.1}s ({:.0}/s)",
        post_at.elapsed().as_secs_f64(),
        posted as f64 / post_at.elapsed().as_secs_f64().max(1e-9)
    );

    let ok = verify(&pool, posted).await?;
    pool.close().await;
    println!(
        "{} in {:.1}s",
        if ok {
            "ZERO EVENTS LOST"
        } else {
            "EVENTS LOST — FAIL"
        },
        overall.elapsed().as_secs_f64()
    );
    Ok(ok)
}

fn etb(amount: i64) -> Money {
    Money::from_minor(amount, Currency::ETB)
}

/// Drains the whole event stream by cursor and checks it against the journal:
/// one event per committed entry, strictly increasing cursors, and the chain
/// positions the gap-free run `1..=N`.
async fn verify(pool: &sqlx::PgPool, posted: u64) -> Result<bool> {
    let mut conn = pool.acquire().await?;

    // The set checks, in SQL: no committed entry without an event, no event
    // without an entry, and exactly one event per entry.
    let entries: i64 = sqlx::query_scalar("SELECT count(*) FROM journal_entries")
        .fetch_one(&mut *conn)
        .await?;
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM outbox")
        .fetch_one(&mut *conn)
        .await?;
    let distinct_entries: i64 = sqlx::query_scalar("SELECT count(DISTINCT entry_id) FROM outbox")
        .fetch_one(&mut *conn)
        .await?;
    let entries_without_event: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM journal_entries e
          WHERE NOT EXISTS (SELECT 1 FROM outbox o WHERE o.entry_id = e.id)",
    )
    .fetch_one(&mut *conn)
    .await?;
    let events_without_entry: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox o
          WHERE NOT EXISTS (SELECT 1 FROM entry_ids e WHERE e.id = o.entry_id)",
    )
    .fetch_one(&mut *conn)
    .await?;

    // The read path: drain every page and confirm the cursor is strictly
    // increasing and the chain positions are 1..=events with no gap.
    let mut after = None;
    let mut drained: i64 = 0;
    let mut last_cursor = 0u64;
    let mut positions_ok = true;
    let mut expected_position = 1u64;
    loop {
        let page = events_after(&mut conn, after, None, mezgeb_engine::MAX_PAGE).await?;
        if page.events.is_empty() {
            break;
        }
        for event in &page.events {
            drained += 1;
            if event.cursor <= last_cursor {
                positions_ok = false;
            }
            last_cursor = event.cursor;
            if event.chain_position != expected_position {
                positions_ok = false;
            }
            expected_position += 1;
        }
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }

    let mut ok = true;
    let check = |ok: &mut bool, pass: bool, label: &str| {
        if pass {
            println!("    ok: {label}");
        } else {
            println!("    FAIL: {label}");
            *ok = false;
        }
    };
    check(
        &mut ok,
        entries == i64::try_from(posted).unwrap_or(-1),
        "journal holds every posted entry",
    );
    check(&mut ok, events == entries, "one event per entry (count)");
    check(
        &mut ok,
        distinct_entries == entries,
        "no duplicate event for an entry",
    );
    check(
        &mut ok,
        entries_without_event == 0,
        "no entry is missing its event (zero loss)",
    );
    check(
        &mut ok,
        events_without_entry == 0,
        "no event without an entry",
    );
    check(&mut ok, drained == events, "the cursor drains every event");
    check(
        &mut ok,
        positions_ok,
        "cursors increase and chain positions are gap-free 1..=N",
    );
    Ok(ok)
}
