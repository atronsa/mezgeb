//! Archiving and restoring a month's partitions (step 3.04, ADR-0024, §10).
//!
//! Rehearses the restore procedure that is the step's exit gate: a past month
//! is detached from every partitioned table and attached back, and the restored
//! data is proven identical by its checksum.

mod support;

use mezgeb_engine::{ArchiveMonth, archive_month, restore_month};
use sqlx::{Acquire, PgConnection, Row};
use support::{Server, TestResult};

const ENTRY: &str = "d0000000-0000-7000-8000-000000000601";
const ASSET: &str = "a0000000-0000-7000-8000-000000000001";
const LIABILITY: &str = "a0000000-0000-7000-8000-000000000002";

/// Opens two accounts and posts one balanced entry dated in `yyyy_mm_15`, after
/// making sure the three tables have that month's partition. Raw SQL, because
/// the engine only ever posts at the current instant and this needs a past one.
async fn seed_past_month(conn: &mut PgConnection, yyyy_mm_15: &str) -> TestResult {
    let period: i64 = sqlx::query_scalar("SELECT id FROM periods WHERE status = 'open' LIMIT 1")
        .fetch_one(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO accounts
             (id, code, sub_account, name, account_type, currency, status, allow_negative,
              debits_total, credits_total, version, created_at)
         VALUES ($1::uuid, 1000, 'cust-a', 'A', 'asset', 'USD', 'open', true, 50, 0, 0, now()),
                ($2::uuid, 2000, 'cust-b', 'B', 'liability', 'USD', 'open', true, 0, 50, 0, now())
         ON CONFLICT DO NOTHING",
    )
    .bind(ASSET)
    .bind(LIABILITY)
    .execute(&mut *conn)
    .await?;
    for table in ["journal_entries", "journal_lines", "audit_events"] {
        sqlx::query("SELECT mezgeb_ensure_month_partition($1, $2::timestamptz)")
            .bind(table)
            .bind(yyyy_mm_15)
            .execute(&mut *conn)
            .await?;
    }
    let mut tx = conn.begin().await?;
    sqlx::query(
        "INSERT INTO journal_entries
             (id, client_id, idempotency_key, metadata, recorded_time, kind, period_id)
         VALUES ($1::uuid, gen_random_uuid(), 'arch-601', '{}'::jsonb, $2::timestamptz, 'standard', $3)",
    )
    .bind(ENTRY)
    .bind(yyyy_mm_15)
    .bind(period)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO journal_lines
             (entry_id, line_no, account_id, side, amount, currency, debits_after, credits_after,
              entry_seq, recorded_time)
         SELECT $1::uuid, v.n, v.acct::uuid, v.side, 50, 'USD', v.dafter, v.cafter,
                (SELECT sequence FROM journal_entries WHERE id = $1::uuid), $2::timestamptz
           FROM (VALUES (0, $3, 'debit', 50, 0), (1, $4, 'credit', 0, 50))
                AS v(n, acct, side, dafter, cafter)",
    )
    .bind(ENTRY)
    .bind(yyyy_mm_15)
    .bind(ASSET)
    .bind(LIABILITY)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Whether the parent tables still show the seeded entry and its lines.
async fn parent_sees(conn: &mut PgConnection) -> Result<(i64, i64), sqlx::Error> {
    let row = sqlx::query(
        "SELECT (SELECT count(*) FROM journal_entries WHERE id = $1::uuid) AS e,
                (SELECT count(*) FROM journal_lines WHERE entry_id = $1::uuid) AS l",
    )
    .bind(ENTRY)
    .fetch_one(conn)
    .await?;
    Ok((row.get("e"), row.get("l")))
}

/// A past month detaches from every table and attaches back byte-for-byte.
#[tokio::test]
async fn a_month_archives_and_restores_unchanged() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    // Archiving alters the partitioned tables, so it is the owner's job.
    let mut owner = db.owner().await?;
    seed_past_month(&mut owner, "2025-06-15").await?;
    assert_eq!(parent_sees(&mut owner).await?, (1, 2), "seeded");

    let month = ArchiveMonth::new(2025, 6)?;
    let archived = archive_month(&mut owner, month).await?;
    assert_eq!(archived.month, "2025-06");
    assert_eq!(
        archived
            .tables
            .iter()
            .map(|t| t.table.as_str())
            .collect::<Vec<_>>(),
        ["journal_entries", "journal_lines", "audit_events"]
    );
    let entries = &archived.tables[0];
    let lines = &archived.tables[1];
    assert_eq!((entries.rows, lines.rows), (1, 2));
    assert_eq!(
        parent_sees(&mut owner).await?,
        (0, 0),
        "the live tables no longer carry the archived month"
    );

    let restored = restore_month(&mut owner, month).await?;
    assert_eq!(
        parent_sees(&mut owner).await?,
        (1, 2),
        "the month is back on the live tables"
    );
    // Byte-for-byte: every table's checksum and row count survived the trip.
    assert_eq!(
        restored.tables, archived.tables,
        "restored data differs from what was archived"
    );

    db.drop().await?;
    Ok(())
}

/// The current month cannot be archived: its partitions are live.
#[tokio::test]
async fn the_current_month_cannot_be_archived() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let mut owner = db.owner().await?;

    let now = sqlx::query(
        "SELECT extract(year FROM now())::int AS y, extract(month FROM now())::int AS m",
    )
    .fetch_one(&mut owner)
    .await?;
    let month = ArchiveMonth::new(now.get::<i32, _>("y"), now.get::<i32, _>("m") as u32)?;

    let Err(error) = archive_month(&mut owner, month).await else {
        return Err("archiving the current month should have been refused".into());
    };
    assert!(
        error.to_string().contains("before the current one"),
        "unexpected error: {error}"
    );

    db.drop().await?;
    Ok(())
}
