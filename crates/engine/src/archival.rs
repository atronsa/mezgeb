//! Archiving and restoring a month's partitions (step 3.04, ADR-0024, §10).
//!
//! Retention keeps financial history for years without letting the live tables
//! grow without bound. An old month, once its period is closed and its chains
//! are checkpointed, can be *detached* from its parent table: its rows stay in
//! the database as a standalone table, out of the live table's indexes and
//! vacuum, and can be exported (with the checksum this module computes) and
//! moved to cheaper storage. Nothing is deleted within the retention period.
//!
//! [`archive_month`] detaches a month across all three partitioned tables, and
//! [`restore_month`] attaches them back; a restore is byte-for-byte the data
//! that was archived, which the checksum proves. The operator's steps, and the
//! export and retention policy, are in `docs/runbooks/archive-partitions.md`.
//!
//! The order matters because `journal_lines` has a composite foreign key into
//! `journal_entries`, co-partitioned by month. Archiving detaches the lines
//! partition first, drops the foreign key the detached table keeps to the live
//! `journal_entries` (its per-partition clones cascade), then detaches the
//! entries partition; `audit_events` has no incoming key and goes on its own.
//! Restoring attaches entries before lines, so the key validates, then audit.

use std::fmt;

use mezgeb_core::LedgerError;
use sqlx::{Acquire, PgConnection, Row};

use crate::rows::db;

/// The partitioned tables, in the order a restore attaches them: a referenced
/// table before the one whose foreign key points at it.
const RESTORE_ORDER: [&str; 3] = ["journal_entries", "journal_lines", "audit_events"];

/// A calendar month, the unit of archival.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArchiveMonth {
    year: i32,
    month: u32,
}

impl ArchiveMonth {
    /// A month from its year and 1-based month number.
    pub fn new(year: i32, month: u32) -> Result<Self, String> {
        if !(1..=12).contains(&month) {
            return Err(format!("month must be 1..=12, not {month}"));
        }
        if !(1970..=9999).contains(&year) {
            return Err(format!("year must be 1970..=9999, not {year}"));
        }
        Ok(Self { year, month })
    }

    /// Parses `YYYY-MM`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (year, month) = text
            .split_once('-')
            .ok_or_else(|| format!("month must be YYYY-MM, not {text:?}"))?;
        let year = year
            .parse::<i32>()
            .map_err(|_| format!("year is not a number in {text:?}"))?;
        let month = month
            .parse::<u32>()
            .map_err(|_| format!("month is not a number in {text:?}"))?;
        Self::new(year, month)
    }

    /// The `YYYYMM` partition-name suffix (migration 0019).
    fn suffix(&self) -> String {
        format!("{:04}{:02}", self.year, self.month)
    }

    /// The partition of `table` for this month, e.g. `journal_lines_202506`.
    fn partition(&self, table: &str) -> String {
        format!("{table}_{}", self.suffix())
    }
}

impl fmt::Display for ArchiveMonth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}", self.year, self.month)
    }
}

/// One partitioned table's archived (or restored) month.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedTable {
    /// The partitioned parent, e.g. `journal_entries`.
    pub table: String,
    /// The partition, e.g. `journal_entries_202506`.
    pub partition: String,
    /// Rows in the partition.
    pub rows: i64,
    /// An order-independent MD5 of the partition's rows, for the export to be
    /// checked against and a restore to be proven identical.
    pub checksum: String,
}

/// What [`archive_month`] or [`restore_month`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveReport {
    /// The month, as `YYYY-MM`.
    pub month: String,
    /// One entry per partitioned table, in [`RESTORE_ORDER`].
    pub tables: Vec<ArchivedTable>,
}

impl fmt::Display for ArchiveReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "month {}:", self.month)?;
        for t in &self.tables {
            writeln!(
                f,
                "  {}: {} row(s), checksum {}",
                t.partition, t.rows, t.checksum
            )?;
        }
        Ok(())
    }
}

/// Detaches the month's partition from every partitioned table, leaving the
/// rows as standalone tables to export and move. Refuses a month that is not
/// yet in the past, or whose partitions are not currently attached. All or
/// nothing: it runs in one transaction. The returned checksums are of the data
/// as archived.
pub async fn archive_month(
    conn: &mut PgConnection,
    month: ArchiveMonth,
) -> Result<ArchiveReport, LedgerError> {
    let (_, _, is_past) = month_bounds(conn, month).await?;
    if !is_past {
        return Err(LedgerError::Storage(format!(
            "cannot archive {month}: only a month before the current one can be archived"
        )));
    }
    for table in RESTORE_ORDER {
        let part = month.partition(table);
        if !is_attached(conn, &part).await? {
            return Err(LedgerError::Storage(format!(
                "cannot archive {month}: {part} is not an attached partition"
            )));
        }
    }

    let mut tx = conn.begin().await.map_err(db)?;
    // Checksum each partition while it is still attached and whole.
    let mut tables = Vec::with_capacity(RESTORE_ORDER.len());
    for table in RESTORE_ORDER {
        let partition = month.partition(table);
        let (rows, checksum) = table_checksum(&mut *tx, &partition).await?;
        tables.push(ArchivedTable {
            table: table.to_owned(),
            partition,
            rows,
            checksum,
        });
    }

    // Detach the referencing side first, free its retained key, then the rest.
    detach(&mut *tx, "journal_lines", &month.partition("journal_lines")).await?;
    drop_entry_foreign_keys(&mut *tx, &month.partition("journal_lines")).await?;
    detach(
        &mut *tx,
        "journal_entries",
        &month.partition("journal_entries"),
    )
    .await?;
    detach(&mut *tx, "audit_events", &month.partition("audit_events")).await?;

    tx.commit().await.map_err(db)?;
    Ok(ArchiveReport {
        month: month.to_string(),
        tables,
    })
}

/// Attaches a previously archived month back onto every partitioned table, in
/// one transaction. Refuses a month whose standalone tables are missing or are
/// already attached. The returned checksums prove the restored data is the data
/// that was archived.
pub async fn restore_month(
    conn: &mut PgConnection,
    month: ArchiveMonth,
) -> Result<ArchiveReport, LedgerError> {
    for table in RESTORE_ORDER {
        let part = month.partition(table);
        if !exists(conn, &part).await? {
            return Err(LedgerError::Storage(format!(
                "cannot restore {month}: {part} does not exist to attach"
            )));
        }
        if is_attached(conn, &part).await? {
            return Err(LedgerError::Storage(format!(
                "cannot restore {month}: {part} is already attached"
            )));
        }
    }
    let (lo, hi, _) = month_bounds(conn, month).await?;

    let mut tx = conn.begin().await.map_err(db)?;
    // Entries before lines, so the composite foreign key validates on attach.
    for table in RESTORE_ORDER {
        attach(&mut *tx, table, &month.partition(table), &lo, &hi).await?;
    }
    let mut tables = Vec::with_capacity(RESTORE_ORDER.len());
    for table in RESTORE_ORDER {
        let partition = month.partition(table);
        let (rows, checksum) = table_checksum(&mut *tx, &partition).await?;
        tables.push(ArchivedTable {
            table: table.to_owned(),
            partition,
            rows,
            checksum,
        });
    }
    tx.commit().await.map_err(db)?;
    Ok(ArchiveReport {
        month: month.to_string(),
        tables,
    })
}

/// The month's `[start, end)` bounds as the database renders them (so an attach
/// matches the partition the ensure functions would create), and whether the
/// month is before the current one.
async fn month_bounds(
    conn: &mut PgConnection,
    month: ArchiveMonth,
) -> Result<(String, String, bool), LedgerError> {
    let row = sqlx::query(
        "SELECT date_trunc('month', make_date($1, $2, 1)::timestamptz)::text AS lo,
                (date_trunc('month', make_date($1, $2, 1)::timestamptz)
                     + interval '1 month')::text AS hi,
                date_trunc('month', make_date($1, $2, 1)::timestamptz)
                    < date_trunc('month', now()) AS past",
    )
    .bind(month.year)
    .bind(month.month as i32)
    .fetch_one(&mut *conn)
    .await
    .map_err(db)?;
    Ok((row.get("lo"), row.get("hi"), row.get("past")))
}

/// Whether `relname` exists in `public`.
async fn exists(conn: &mut PgConnection, relname: &str) -> Result<bool, LedgerError> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = 'public' AND c.relname = $1",
    )
    .bind(relname)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    Ok(found.is_some())
}

/// Whether `relname` is currently an attached partition.
async fn is_attached(conn: &mut PgConnection, relname: &str) -> Result<bool, LedgerError> {
    let attached: Option<bool> = sqlx::query_scalar(
        "SELECT c.relispartition FROM pg_class c
          JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND c.relname = $1",
    )
    .bind(relname)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    Ok(attached == Some(true))
}

/// The row count and an order-independent MD5 of a table's rows. Independent of
/// physical order because each row is hashed and the hashes are sorted, so an
/// export and a restore of the same rows always match.
async fn table_checksum(
    conn: &mut PgConnection,
    table: &str,
) -> Result<(i64, String), LedgerError> {
    // `table` is built from a fixed table list and a validated YYYYMM, never
    // from user text, so it is safe to interpolate into the query.
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT count(*)::int8 AS rows,
                md5(coalesce(string_agg(h, '' ORDER BY h), '')) AS checksum
           FROM (SELECT md5(t::text) AS h FROM public.{table} t) s"
    )))
    .fetch_one(&mut *conn)
    .await
    .map_err(db)?;
    Ok((row.get("rows"), row.get("checksum")))
}

/// Detaches a partition from its parent.
async fn detach(conn: &mut PgConnection, parent: &str, partition: &str) -> Result<(), LedgerError> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER TABLE public.{parent} DETACH PARTITION public.{partition}"
    )))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(())
}

/// Attaches a standalone table as `parent`'s partition for `[lo, hi)`.
async fn attach(
    conn: &mut PgConnection,
    parent: &str,
    partition: &str,
    lo: &str,
    hi: &str,
) -> Result<(), LedgerError> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER TABLE public.{parent} ATTACH PARTITION public.{partition} \
         FOR VALUES FROM ('{lo}') TO ('{hi}')"
    )))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(())
}

/// Drops the top-level foreign keys a detached `journal_lines` table keeps into
/// `journal_entries`; their per-partition clones cascade. The account and
/// currency keys are left, so the archived rows still describe themselves.
async fn drop_entry_foreign_keys(
    conn: &mut PgConnection,
    partition: &str,
) -> Result<(), LedgerError> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT conname FROM pg_constraint
          WHERE conrelid = to_regclass('public.' || $1)
            AND contype = 'f' AND conparentid = 0
            AND confrelid::regclass::text = 'journal_entries'",
    )
    .bind(partition)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    for name in names {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE public.{partition} DROP CONSTRAINT \"{name}\""
        )))
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    }
    Ok(())
}
