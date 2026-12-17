//! Rolling monthly partitions ahead of the calendar (step 3.04, ADR-0024).
//!
//! `audit_events`, `journal_entries` and `journal_lines` are range-partitioned
//! by month, and a row whose month has no partition cannot be written. The
//! `mezgeb_ensure_*` SQL functions (migration 0019) create a month's partition
//! when it is missing; [`ensure_partitions_ahead`] calls them for every
//! partitioned table so the coming months always have somewhere to land before
//! the calendar reaches them.
//!
//! The job is idempotent -- a month that already has its partition is left
//! untouched -- so it is safe to run on any schedule, and running it twice does
//! nothing the second time. A scheduler is meant to run it monthly with a few
//! months of lead; the operator's steps are in
//! `docs/runbooks/maintain-partitions.md`. The CLI entry point is
//! `mezgeb-cli ensure-partitions`.

use std::fmt;

use mezgeb_core::LedgerError;
use sqlx::{PgConnection, Row};

use crate::rows::db;

/// The partitioned parents (ADR-0024), oldest schema first.
pub const PARTITIONED_TABLES: [&str; 3] = ["audit_events", "journal_entries", "journal_lines"];

/// What one run of [`ensure_partitions_ahead`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionMaintenanceReport {
    /// The lead asked for: the current month plus this many months.
    pub months_ahead: i32,
    /// One entry per partitioned table, in [`PARTITIONED_TABLES`] order.
    pub tables: Vec<TablePartitions>,
}

/// One partitioned table's month partitions after the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TablePartitions {
    /// The partitioned parent.
    pub table: String,
    /// The `YYYYMM` of each month partition this run created, in order; empty
    /// when every month already had its partition.
    pub created: Vec<String>,
    /// The `YYYYMM` of every month partition the table now has, in order.
    pub present: Vec<String>,
}

impl PartitionMaintenanceReport {
    /// The month partitions created across all tables.
    pub fn created(&self) -> usize {
        self.tables.iter().map(|t| t.created.len()).sum()
    }
}

impl fmt::Display for PartitionMaintenanceReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "partitions ensured {} month(s) ahead of the current month:",
            self.months_ahead
        )?;
        for table in &self.tables {
            let created = if table.created.is_empty() {
                "none created".to_owned()
            } else {
                format!("created {}", table.created.join(", "))
            };
            writeln!(
                f,
                "  {}: {} partition(s), {created}",
                table.table,
                table.present.len()
            )?;
        }
        Ok(())
    }
}

/// Ensures each partitioned table has a partition for the current month and the
/// next `months` months, creating only the ones that are missing. A negative
/// `months` is treated as zero (the current month alone). Idempotent.
pub async fn ensure_partitions_ahead(
    conn: &mut PgConnection,
    months: i32,
) -> Result<PartitionMaintenanceReport, LedgerError> {
    let mut tables = Vec::with_capacity(PARTITIONED_TABLES.len());
    for parent in PARTITIONED_TABLES {
        let before = month_partitions(conn, parent).await?;
        sqlx::query("SELECT mezgeb_ensure_partitions_ahead($1, $2)")
            .bind(parent)
            .bind(months)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
        let present = month_partitions(conn, parent).await?;
        let created = present
            .iter()
            .filter(|month| !before.contains(*month))
            .cloned()
            .collect();
        tables.push(TablePartitions {
            table: parent.to_owned(),
            created,
            present,
        });
    }
    Ok(PartitionMaintenanceReport {
        months_ahead: months,
        tables,
    })
}

/// The `YYYYMM` suffixes of a partitioned table's month partitions, in order.
async fn month_partitions(
    conn: &mut PgConnection,
    parent: &str,
) -> Result<Vec<String>, LedgerError> {
    let rows = sqlx::query(
        "SELECT c.relname
           FROM pg_inherits i
           JOIN pg_class c ON c.oid = i.inhrelid
          WHERE i.inhparent = to_regclass('public.' || $1)
          ORDER BY c.relname",
    )
    .bind(parent)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let name: String = row.get("relname");
            // Partition names are <parent>_YYYYMM (migration 0019).
            name.rsplit_once('_')
                .map(|(_, suffix)| suffix.to_owned())
                .filter(|suffix| suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect())
}
