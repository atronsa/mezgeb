//! The bulk dataset loader (step 3.02).
//!
//! Indexing and query-plan work (3.02) needs a *large* journal to measure
//! against — 100M lines, the scale at which a sequential scan stops being free.
//! Posting that through the engine is hopeless: it would take days and would
//! serialise on the very write ceiling 3.01 identified. So this loads
//! out-of-band.
//!
//! The loader (re)creates a **persistent** database, runs the migrations, opens
//! a bank and the wallets through the engine (a few thousand rows, correctness
//! over speed), then `COPY`s a synthetic journal straight into
//! `journal_entries` and `journal_lines` with `session_replication_role =
//! replica`, which suspends the per-row and deferred balance triggers and the
//! foreign-key checks for the loading session. The `CHECK`, `NOT NULL`, `UNIQUE`
//! and primary-key constraints still hold, so the rows are structurally valid as
//! they land; the balance invariant the triggers would have enforced is instead
//! checked once, in bulk, after the load.
//!
//! The dataset is deliberately simple: every entry is a two-line deposit from
//! the bank (asset 1010) to one wallet (liability 2010), round-robin across the
//! wallets. That keeps every account on the correct side of zero by
//! construction (INV-8) and every entry balanced, while giving each wallet a
//! long, time-ordered history — the shape the 3.02 read queries walk. The
//! per-line running totals (`debits_after` / `credits_after`, INV-6) are
//! computed as the rows are generated; each account's final totals are set from
//! the lines in one aggregate pass.
//!
//! This is loader-only. It does not write the tamper-evidence chain
//! (`entry_chain`) or receipts: those are not read by the 3.02 hot-path queries,
//! and the write path is 3.01's subject, not this step's.

use std::fmt::Write as _;
use std::time::Instant;

use mezgeb_core::{Chart, Ledger};
use mezgeb_engine::{MIGRATOR, PgStore};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection};

use crate::{CHART, Config, Result, bank, client, role, uuid7, wallet};

/// Santim per deposit. Small, so even a wallet taking millions of deposits
/// stays far below the BIGINT ceiling.
const AMOUNT: i64 = 100;

/// Entry-id namespace, clear of the account ids (`bank` = 1, wallet `n` =
/// `0x10000 + n`), so generated entry ids never collide with account ids.
const ENTRY_ID_BASE: u64 = 0x1_0000_0000;

/// Rows per `COPY` network flush. Big enough that the per-send overhead is
/// negligible, small enough that the text buffer stays cache-friendly.
const FLUSH_ROWS: u64 = 50_000;

/// A database name we are about to interpolate into `CREATE`/`DROP DATABASE`,
/// which cannot take a bind parameter. Only a plain identifier is allowed.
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
        Err(format!("--load-db {name:?} must be a plain identifier (letters, digits, _)").into())
    }
}

pub(crate) async fn run(config: Config) -> Result<bool> {
    check_db_name(&config.load_db)?;
    let entries = config.load_entries;
    let wallets = config.wallets;
    let lines = entries.checked_mul(2).ok_or("too many entries")?;
    let database = config.load_db.clone();
    let admin: PgConnectOptions = config.database_url.parse()?;

    println!(
        "loading {entries} entries ({lines} lines) across {wallets} wallets into {database:?}"
    );
    let overall = Instant::now();

    // (Re)create the persistent database and migrate it as the owner.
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

    // Open the bank and the wallets through the engine: correct by construction,
    // and only a few thousand rows.
    let accounts_at = Instant::now();
    let chart = Chart::from_toml(CHART)?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(role(&admin, &database, "mezgeb_app"))
        .await?;
    let mut store = PgStore::new(pool.clone(), client()?);
    store.open_account(bank()?, &chart, "1010").await?;
    for n in 0..wallets {
        store
            .open_account(wallet(n)?, &chart, &format!("2010:cust-{n}"))
            .await?;
    }
    pool.close().await;
    println!(
        "    opened {} accounts in {:.1}s",
        wallets + 1,
        accounts_at.elapsed().as_secs_f64()
    );

    // COPY the journal as the superuser, with the triggers and FK checks off for
    // the loading session only.
    let mut conn = PgConnection::connect_with(&admin.clone().database(&database)).await?;
    conn.execute("SET session_replication_role = replica")
        .await?;

    // Every entry must name a period (CHECK journal_entries_has_period). The
    // migration seeds one open 'initial' period; put every entry in it.
    let period_id: i64 = sqlx::query_scalar("SELECT id FROM periods WHERE label = 'initial'")
        .fetch_one(&mut conn)
        .await?;

    let copy_at = Instant::now();
    copy_entries(&mut conn, entries, period_id).await?;
    copy_lines(&mut conn, entries, wallets).await?;
    println!(
        "    copied {lines} lines in {:.1}s ({:.0} lines/s)",
        copy_at.elapsed().as_secs_f64(),
        lines as f64 / copy_at.elapsed().as_secs_f64().max(1e-9)
    );

    set_account_totals(&mut conn).await?;
    conn.execute("SET session_replication_role = origin")
        .await?;

    let ok = validate(&mut conn, entries, lines).await?;

    println!("    ANALYZE ...");
    conn.execute("ANALYZE").await?;
    conn.close().await?;

    println!(
        "{} in {:.1}s — database {database:?} is ready for plan review",
        if ok { "loaded" } else { "LOADED WITH ERRORS" },
        overall.elapsed().as_secs_f64()
    );
    Ok(ok)
}

/// COPY the journal entries. `recorded_time` is left to its `clock_timestamp()`
/// default, which advances across the load, so the rows carry an increasing
/// time the balance-at-time queries can filter on. `sequence` is left to its
/// identity default, assigned in COPY order.
async fn copy_entries(conn: &mut PgConnection, entries: u64, period_id: i64) -> Result<()> {
    let client = uuid7(0xbe4c);
    let mut copier = conn
        .copy_in_raw(
            "COPY journal_entries (id, client_id, idempotency_key, period_id)
             FROM STDIN (FORMAT text)",
        )
        .await?;
    let mut buf = String::with_capacity(1 << 20);
    for i in 0..entries {
        let id = uuid7(ENTRY_ID_BASE + i);
        writeln!(buf, "{id}\t{client}\tload-{i}\t{period_id}")?;
        if (i + 1) % FLUSH_ROWS == 0 {
            copier.send(buf.as_bytes()).await?;
            buf.clear();
        }
    }
    if !buf.is_empty() {
        copier.send(buf.as_bytes()).await?;
    }
    copier.finish().await?;
    Ok(())
}

/// COPY the journal lines: two per entry — the bank debited, one wallet
/// credited — with the running `*_after` totals computed as the rows are made.
async fn copy_lines(conn: &mut PgConnection, entries: u64, wallets: u64) -> Result<()> {
    let bank = bank()?.as_uuid().to_string();
    let mut wallet_ids = Vec::with_capacity(usize::try_from(wallets)?);
    for n in 0..wallets {
        wallet_ids.push(wallet(n)?.as_uuid().to_string());
    }

    let mut bank_debits: i64 = 0;
    let mut wallet_credits = vec![0i64; usize::try_from(wallets)?];

    let mut copier = conn
        .copy_in_raw(
            "COPY journal_lines
                 (entry_id, line_no, account_id, side, amount, currency, debits_after,
                  credits_after, entry_seq)
             FROM STDIN (FORMAT text)",
        )
        .await?;
    let mut buf = String::with_capacity(1 << 20);
    for i in 0..entries {
        let entry = uuid7(ENTRY_ID_BASE + i);
        let payer = usize::try_from(i % wallets)?;
        bank_debits += AMOUNT;
        wallet_credits[payer] += AMOUNT;
        // entry_seq matches the identity `sequence` the entry COPY assigned: on
        // a fresh table COPY numbers the rows from 1 in order, so entry `i` is
        // sequence `i + 1`. Both lines of the entry carry it (step 3.02).
        let seq = i + 1;
        // line 0: bank debit; line 1: wallet credit.
        writeln!(
            buf,
            "{entry}\t0\t{bank}\tdebit\t{AMOUNT}\tETB\t{bank_debits}\t0\t{seq}"
        )?;
        writeln!(
            buf,
            "{entry}\t1\t{}\tcredit\t{AMOUNT}\tETB\t0\t{}\t{seq}",
            wallet_ids[payer], wallet_credits[payer]
        )?;
        if (i + 1) % FLUSH_ROWS == 0 {
            copier.send(buf.as_bytes()).await?;
            buf.clear();
        }
    }
    if !buf.is_empty() {
        copier.send(buf.as_bytes()).await?;
    }
    copier.finish().await?;
    Ok(())
}

/// Set each account's running totals from its lines, in one aggregate pass, so
/// the stored totals match the journal exactly (INV-6). The account guard is
/// suspended for this session, so the zero-to-final jump is allowed.
async fn set_account_totals(conn: &mut PgConnection) -> Result<()> {
    conn.execute(
        "UPDATE accounts a
            SET debits_total  = t.d,
                credits_total = t.c
           FROM (SELECT account_id,
                        coalesce(sum(amount) FILTER (WHERE side = 'debit'),  0)::bigint AS d,
                        coalesce(sum(amount) FILTER (WHERE side = 'credit'), 0)::bigint AS c
                   FROM journal_lines
                  GROUP BY account_id) t
          WHERE a.id = t.account_id",
    )
    .await?;
    Ok(())
}

/// Check the row counts and that every entry balances — the invariant the
/// suspended triggers would have enforced per row.
async fn validate(conn: &mut PgConnection, entries: u64, lines: u64) -> Result<bool> {
    let entry_count: i64 = sqlx::query_scalar("SELECT count(*) FROM journal_entries")
        .fetch_one(&mut *conn)
        .await?;
    let line_count: i64 = sqlx::query_scalar("SELECT count(*) FROM journal_lines")
        .fetch_one(&mut *conn)
        .await?;
    let unbalanced: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (
             SELECT entry_id
               FROM journal_lines
              GROUP BY entry_id
             HAVING coalesce(sum(amount) FILTER (WHERE side = 'debit'),  0)
                 <> coalesce(sum(amount) FILTER (WHERE side = 'credit'), 0)
         ) x",
    )
    .fetch_one(&mut *conn)
    .await?;
    // entry_seq was written as i+1, which is correct only if the identity
    // `sequence` really is 1..entries. A line whose entry_seq does not match its
    // entry's sequence would break the denormalisation, so check the bounds.
    let (seq_min, seq_max): (Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT min(sequence), max(sequence) FROM journal_entries")
            .fetch_one(&mut *conn)
            .await?;
    let mismatched: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM journal_lines WHERE entry_seq < 1 OR entry_seq > $1",
    )
    .bind(i64::try_from(entries)?)
    .fetch_one(&mut *conn)
    .await?;

    let mut ok = true;
    if entry_count != i64::try_from(entries)? {
        println!("    FAIL: {entry_count} entries, expected {entries}");
        ok = false;
    }
    if line_count != i64::try_from(lines)? {
        println!("    FAIL: {line_count} lines, expected {lines}");
        ok = false;
    }
    if unbalanced != 0 {
        println!("    FAIL: {unbalanced} unbalanced entries");
        ok = false;
    }
    if seq_min != Some(1) || seq_max != Some(i64::try_from(entries)?) {
        println!("    FAIL: sequence range is {seq_min:?}..{seq_max:?}, expected 1..{entries}");
        ok = false;
    }
    if mismatched != 0 {
        println!("    FAIL: {mismatched} lines with out-of-range entry_seq");
        ok = false;
    }
    if ok {
        println!("    validated: {entry_count} entries, {line_count} lines, all balanced");
    }
    Ok(ok)
}
