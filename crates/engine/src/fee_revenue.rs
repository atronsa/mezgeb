//! Fee revenue by period and channel (step 3.05).
//!
//! Fees are credited to the revenue accounts (ADR-0014: 4010 payment fee
//! revenue), and a refund's fee give-back debits them back; the net on the
//! normal side (credit) is the fee earned. The channel the customer used
//! (`qr`, `card_tap`, …) is kept as the payment entry's `channel` metadata,
//! never a separate account (ADR-0014). This report sums the revenue accounts'
//! lines over a window, net, broken down by that channel.
//!
//! Unlike the balance sheet and income statement it reads the journal lines,
//! not a snapshot: a period snapshot carries each account's totals but not the
//! channel they came through, which lives on the entry.

use std::collections::BTreeMap;

use mezgeb_core::{AccountId, Currency, LedgerError, Timestamp};
use sqlx::{PgConnection, Row};

use crate::rows::{ACCOUNT_COLUMNS, account_from_row, db};

/// The window a fee-revenue report covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeeWindow {
    /// Every fee ever earned, up to now.
    AllTime,
    /// The fees earned during one closed period (its entries only).
    Period(i64),
    /// The fees from entries recorded in `[from, to)`.
    Between { from: Timestamp, to: Timestamp },
}

/// One account's fee revenue through one channel over the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeeRevenueRow {
    pub account: AccountId,
    /// As written in the chart: `4010`.
    pub reference: String,
    pub currency: Currency,
    /// The channel from the entry's metadata, or `None` for fee lines on an
    /// entry with no channel (for example a fee adjustment).
    pub channel: Option<String>,
    /// Credits minus debits on the account (its normal side is credit): fees
    /// earned, net of fees given back.
    pub net: i64,
}

/// Fee revenue over a window, one row per account and channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeeRevenue {
    pub window: FeeWindow,
    pub rows: Vec<FeeRevenueRow>,
}

impl FeeRevenue {
    /// Net fee revenue per currency, across every account and channel.
    pub fn total(&self) -> BTreeMap<Currency, i64> {
        let mut totals = BTreeMap::new();
        for row in &self.rows {
            *totals.entry(row.currency).or_insert(0) += row.net;
        }
        totals
    }

    /// Net fee revenue per channel (summed over accounts), per currency.
    pub fn by_channel(&self) -> BTreeMap<Option<String>, BTreeMap<Currency, i64>> {
        let mut by: BTreeMap<Option<String>, BTreeMap<Currency, i64>> = BTreeMap::new();
        for row in &self.rows {
            *by.entry(row.channel.clone())
                .or_default()
                .entry(row.currency)
                .or_insert(0) += row.net;
        }
        by
    }
}

/// `timestamptz` from a microsecond parameter, in SQL.
const AT: &str = "timestamptz 'epoch' + $PARAM::bigint * interval '1 microsecond'";

/// The fee revenue over `window`, by account and channel.
pub async fn fee_revenue(
    conn: &mut PgConnection,
    window: FeeWindow,
) -> Result<FeeRevenue, LedgerError> {
    let columns = ACCOUNT_COLUMNS
        .split(", ")
        .map(|c| format!("a.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    // `a.id` is the accounts' primary key, so grouping by it lets the other
    // account columns and the chart ordering come along, functionally
    // dependent. `channel` is the output alias of the metadata extraction.
    let net = "(coalesce(sum(l.amount) FILTER (WHERE l.side = 'credit'), 0) \
               - coalesce(sum(l.amount) FILTER (WHERE l.side = 'debit'), 0))::bigint AS net";
    let select = format!(
        "SELECT {columns}, e.metadata->>'channel' AS channel, {net}
           FROM journal_lines l
           JOIN journal_entries e ON e.id = l.entry_id
           JOIN accounts a ON a.id = l.account_id
          WHERE a.account_type = 'revenue'"
    );
    let group = "GROUP BY a.id, channel
                 ORDER BY a.code, a.sub_account NULLS FIRST, channel NULLS FIRST";
    let rows = match window {
        FeeWindow::AllTime => {
            sqlx::query(sqlx::AssertSqlSafe(format!("{select} {group}")))
                .fetch_all(&mut *conn)
                .await
        }
        FeeWindow::Period(period) => {
            let found = sqlx::query(
                "SELECT status, after_sequence, last_sequence FROM periods WHERE id = $1",
            )
            .bind(period)
            .fetch_optional(&mut *conn)
            .await
            .map_err(db)?;
            let Some(row) = found else {
                return Err(LedgerError::PeriodNotClosed(period));
            };
            let status: String = row.try_get("status").map_err(db)?;
            if status != "closed" {
                return Err(LedgerError::PeriodNotClosed(period));
            }
            // A closed period always has `last_sequence` (table constraint).
            let after: i64 = row.try_get("after_sequence").map_err(db)?;
            let last: i64 = row.try_get("last_sequence").map_err(db)?;
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "{select} AND l.entry_seq > $1 AND l.entry_seq <= $2 {group}"
            )))
            .bind(after)
            .bind(last)
            .fetch_all(&mut *conn)
            .await
        }
        FeeWindow::Between { from, to } => {
            let lower = AT.replace("$PARAM", "$1");
            let upper = AT.replace("$PARAM", "$2");
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "{select} AND e.recorded_time >= {lower} AND e.recorded_time < {upper} {group}"
            )))
            .bind(from.as_micros())
            .bind(to.as_micros())
            .fetch_all(&mut *conn)
            .await
        }
    }
    .map_err(db)?;

    let rows = rows
        .iter()
        .map(|row| {
            let account = account_from_row(row)?;
            Ok(FeeRevenueRow {
                account: account.id(),
                reference: account.reference(),
                currency: account.currency(),
                channel: row.try_get("channel").map_err(db)?,
                net: row.try_get("net").map_err(db)?,
            })
        })
        .collect::<Result<Vec<_>, LedgerError>>()?;
    Ok(FeeRevenue { window, rows })
}
