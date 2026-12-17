//! The partitioning migration rehearsal (step 3.04, §4/§5/§7).
//!
//! The partitioning migrations (0019..0022) rebuild `journal_entries`,
//! `journal_lines` and `audit_events` into month-partitioned tables, copying
//! every existing row across. In the tests they have only ever run on a handful
//! of rows. Before they are trusted against a real, years-old database, they are
//! rehearsed here at scale.
//!
//! One run: (re)create a database, build the **unpartitioned** schema
//! (migrations through 0018), bulk-load `--entries` synthetic entries spread
//! across `--rehearse-months` past months — straight in with
//! `session_replication_role = replica`, the same verify-clean deposit shape the
//! 3.02 loader uses (`load.rs`) — then apply the partitioning migrations
//! (0019..0022) and time them, and run a **full** verification. The migration
//! copies the loaded history into the month partitions it creates from the
//! data's own `recorded_time` range, so the load's spread of months is what the
//! copy actually exercises.
//!
//! The rehearsal runs this twice. The step is accepted (§7) when both
//! verifications are clean and identical, and the migration's duration — the
//! maintenance window a real cut-over would need — is recorded for each.
//!
//! The absolute numbers only mean something on pinned reference hardware; on a
//! laptop this validates that the migration completes and stays clean at scale,
//! and prints a rough duration.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use mezgeb_core::{Chart, Ledger};
use mezgeb_engine::{MIGRATOR, PgStore, Scope, VerifyOptions, verify};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection};

use crate::{CHART, Config, Result, bank, client, role, uuid7, wallet};

/// Santim per deposit, as in the 3.02 loader: small, so a wallet taking millions
/// stays far below the BIGINT ceiling.
const AMOUNT: i64 = 100;

/// Entry-id namespace, clear of the account ids, so generated entry ids never
/// collide with account ids (as in `load.rs`).
const ENTRY_ID_BASE: u64 = 0x1_0000_0000;

/// Rows per `COPY` network flush.
const FLUSH_ROWS: u64 = 50_000;

/// The last migration before partitioning begins; 0019..0022 are the rehearsal's
/// subject and are applied, timed, after the data is loaded.
const PRE_PARTITION_VERSION: i64 = 18;

/// What one rehearsal run produced. Everything but the timings must match
/// between the two runs for the rehearsal to pass.
struct RunResult {
    load: Duration,
    migration: Duration,
    verify: Duration,
    clean: bool,
    to_sequence: i64,
    lines_checked: i64,
    /// Each finding rendered to a line, both to display and to compare.
    findings: Vec<String>,
}

/// A database name about to be interpolated into `CREATE`/`DROP DATABASE`, which
/// cannot take a bind parameter. Only a plain identifier is allowed.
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
        Err(
            format!("--rehearse-db {name:?} must be a plain identifier (letters, digits, _)")
                .into(),
        )
    }
}

/// The past month a given entry lands in: entries fill the months oldest-first in
/// contiguous blocks, so a later entry (higher `sequence`) never has an earlier
/// `recorded_time` — the ledger a real database would hold.
fn month_index(i: u64, entries: u64, months: u64) -> usize {
    let b = i.saturating_mul(months) / entries.max(1);
    usize::try_from(b.min(months - 1)).unwrap_or(0)
}

pub(crate) async fn run(config: Config) -> Result<bool> {
    check_db_name(&config.rehearse_db)?;
    let entries = config.load_entries;
    let months = config.rehearse_months.max(1);
    let lines = entries.checked_mul(2).ok_or("too many entries")?;
    println!(
        "rehearsing the partitioning migration twice: {entries} entries ({lines} lines) \
         across {months} month(s), database {:?}",
        config.rehearse_db
    );

    let first = rehearse_once(&config, entries, months, 1).await?;
    let second = rehearse_once(&config, entries, months, 2).await?;

    println!("\nsummary");
    print_run(1, &first);
    print_run(2, &second);

    let identical = first.to_sequence == second.to_sequence
        && first.lines_checked == second.lines_checked
        && first.findings == second.findings;
    let clean = first.clean && second.clean;
    println!();
    if clean && identical {
        println!(
            "ACCEPTED: both verifications clean and identical; migration took {:.1}s then {:.1}s",
            first.migration.as_secs_f64(),
            second.migration.as_secs_f64()
        );
    } else {
        if !clean {
            println!("REJECTED: a verification was DIRTY");
        }
        if !identical {
            println!("REJECTED: the two verifications differ");
        }
    }
    Ok(clean && identical)
}

fn print_run(n: u32, r: &RunResult) {
    println!(
        "  run {n}: load {:.1}s, migrate 0019..0022 {:.1}s, verify {:.1}s ({}), \
         {} entries, {} lines checked",
        r.load.as_secs_f64(),
        r.migration.as_secs_f64(),
        r.verify.as_secs_f64(),
        if r.clean { "clean" } else { "DIRTY" },
        r.to_sequence,
        r.lines_checked,
    );
    for finding in &r.findings {
        println!("      {finding}");
    }
}

async fn rehearse_once(
    config: &Config,
    entries: u64,
    months: u64,
    run_no: u32,
) -> Result<RunResult> {
    let database = config.rehearse_db.clone();
    let wallets = config.wallets;
    let admin: PgConnectOptions = config.database_url.parse()?;
    println!("\n--- run {run_no} ---");

    // (Re)create the database.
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

    // Build the schema as it stood before partitioning: migrations through 0018.
    let mut owner = PgConnection::connect_with(&role(&admin, &database, "mezgeb_owner")).await?;
    MIGRATOR.run_to(PRE_PARTITION_VERSION, &mut owner).await?;
    owner.close().await?;

    // Open the bank and wallets through the engine (a few thousand rows, correct
    // by construction). The accounts schema is the same before partitioning.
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

    // Bulk-load the journal with the triggers and FK checks suspended.
    let mut conn = PgConnection::connect_with(&admin.clone().database(&database)).await?;
    conn.execute("SET session_replication_role = replica")
        .await?;
    let period_id: i64 = sqlx::query_scalar("SELECT id FROM periods WHERE label = 'initial'")
        .fetch_one(&mut conn)
        .await?;
    let month_ts = month_timestamps(&mut conn, months).await?;

    let load_at = Instant::now();
    copy_entries(&mut conn, entries, period_id, months, &month_ts).await?;
    copy_lines(&mut conn, entries, wallets, months, &month_ts).await?;
    set_account_totals(&mut conn).await?;
    let load = load_at.elapsed();
    conn.execute("SET session_replication_role = origin")
        .await?;
    conn.close().await?;
    println!("    loaded {entries} entries in {:.1}s", load.as_secs_f64());

    // Apply the partitioning migrations, timed: this is the cut-over.
    let mut owner = PgConnection::connect_with(&role(&admin, &database, "mezgeb_owner")).await?;
    let migrate_at = Instant::now();
    MIGRATOR.run(&mut owner).await?;
    let migration = migrate_at.elapsed();
    owner.close().await?;
    println!("    migrated 0019..0022 in {:.1}s", migration.as_secs_f64());

    // Verify the whole ledger, deterministically (full scope, no settle window,
    // and do not record the run, so the two runs are comparable).
    let mut owner = PgConnection::connect_with(&role(&admin, &database, "mezgeb_owner")).await?;
    let report = verify(
        &mut owner,
        &VerifyOptions {
            scope: Scope::Full,
            settle: Duration::ZERO,
            record: false,
        },
    )
    .await?;
    owner.close().await?;
    print!("    {report}");

    Ok(RunResult {
        load,
        migration,
        verify: report.duration,
        clean: report.is_clean(),
        to_sequence: report.to_sequence,
        lines_checked: report.lines_checked,
        findings: report.findings.iter().map(|f| f.to_string()).collect(),
    })
}

/// The mid-month timestamp of each of the `months` past months, oldest first, as
/// the database renders them — ready to drop straight into the `COPY` stream.
async fn month_timestamps(conn: &mut PgConnection, months: u64) -> Result<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT (date_trunc('month', now()) - make_interval(months => g)
                     + interval '14 days 12 hours')::text
           FROM generate_series($1::int, 1, -1) g",
    )
    .bind(i32::try_from(months)?)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(|(ts,)| ts).collect())
}

/// COPY the entries, each stamped with its month's `recorded_time`. `sequence` is
/// left to its identity default, assigned in COPY order (so entry `i` is
/// sequence `i + 1`, and the oldest months get the lowest sequences).
async fn copy_entries(
    conn: &mut PgConnection,
    entries: u64,
    period_id: i64,
    months: u64,
    month_ts: &[String],
) -> Result<()> {
    let client = uuid7(0xbe4c);
    let mut copier = conn
        .copy_in_raw(
            "COPY journal_entries (id, client_id, idempotency_key, period_id, recorded_time)
             FROM STDIN (FORMAT text)",
        )
        .await?;
    let mut buf = String::with_capacity(1 << 20);
    for i in 0..entries {
        let id = uuid7(ENTRY_ID_BASE + i);
        let ts = &month_ts[month_index(i, entries, months)];
        writeln!(buf, "{id}\t{client}\tload-{i}\t{period_id}\t{ts}")?;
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

/// COPY the lines: two per entry — the bank debited, one wallet credited,
/// round-robin — with the running `*_after` totals computed as the rows are
/// made, in `sequence` order (which the verifier re-walks). Each line carries its
/// entry's `recorded_time`, so a line always lands in the same month partition as
/// its entry (the co-partitioned foreign key needs them aligned).
async fn copy_lines(
    conn: &mut PgConnection,
    entries: u64,
    wallets: u64,
    months: u64,
    month_ts: &[String],
) -> Result<()> {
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
                  credits_after, entry_seq, recorded_time)
             FROM STDIN (FORMAT text)",
        )
        .await?;
    let mut buf = String::with_capacity(1 << 20);
    for i in 0..entries {
        let entry = uuid7(ENTRY_ID_BASE + i);
        let payer = usize::try_from(i % wallets)?;
        bank_debits += AMOUNT;
        wallet_credits[payer] += AMOUNT;
        let seq = i + 1;
        let ts = &month_ts[month_index(i, entries, months)];
        writeln!(
            buf,
            "{entry}\t0\t{bank}\tdebit\t{AMOUNT}\tETB\t{bank_debits}\t0\t{seq}\t{ts}"
        )?;
        writeln!(
            buf,
            "{entry}\t1\t{}\tcredit\t{AMOUNT}\tETB\t0\t{}\t{seq}\t{ts}",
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
/// the stored totals match the journal exactly (INV-5). The account guard is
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
