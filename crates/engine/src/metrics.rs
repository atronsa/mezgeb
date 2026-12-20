//! Metric sources for observability (step 3.09, [ADR-0031]).
//!
//! [`financial_metrics`] reads the ledger's financial truth at scrape time —
//! cheap, because it reads the cached per-account totals on `accounts` and the
//! small recorded-run tables, never a scan of the journal. Engine posting
//! contention is reported separately through the existing [`crate::RetryStats`],
//! which the service shares into its [`crate::PostOptions`] and reads at scrape.
//!
//! The engine does not know what the numbers mean or what thresholds matter;
//! it reports them. The policy (which codes are suspense, what age is stale)
//! lives with the chart and the alert rules.
//!
//! [ADR-0031]: ../../docs/adr/0031-observability-pull-based-prometheus.md

use mezgeb_core::{LedgerError, Timestamp};
use sqlx::{PgConnection, Row};

use crate::rows::{db, storage};

/// Account codes whose net balance is reported as suspense: 9010 Suspense and
/// 9040 Suspense: unexplained bank debits.
const SUSPENSE_CODES: &[i16] = &[9010, 9040];

/// Offline escrow (2050): outstanding offline vouchers' reserved allowance.
const ESCROW_CODES: &[i16] = &[2050];

/// A net balance (credits minus debits) in one currency, in minor units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrencyBalance {
    pub currency: String,
    pub minor: i64,
}

/// Open items under one clearing/suspense account code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearingAge {
    pub code: u16,
    pub open_items: i64,
    /// Age of the oldest open item under this code, in seconds; 0 if none.
    pub oldest_age_seconds: i64,
}

/// Open offline disputes of one reason (`conflict` or `over_limit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDisputes {
    pub reason: String,
    pub open: i64,
}

/// The outcome and age of the most recent verification run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyStatus {
    pub clean: bool,
    pub age_seconds: i64,
}

/// The ledger's financial truth at one instant (`now` from the caller's clock).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FinancialMetrics {
    /// Net balance of the suspense accounts, by currency.
    pub suspense: Vec<CurrencyBalance>,
    /// Net balance of the offline escrow accounts, by currency.
    pub escrow: Vec<CurrencyBalance>,
    /// Open-item count and oldest age for each aged account code.
    pub clearing: Vec<ClearingAge>,
    /// Open offline disputes by reason — the unresolved conflicts.
    pub open_disputes: Vec<OpenDisputes>,
    /// The last verification run, if any has been recorded.
    pub verify: Option<VerifyStatus>,
    /// Age of the newest checkpoint in seconds, if any checkpoint exists.
    pub checkpoint_age_seconds: Option<i64>,
}

/// Read every financial metric for one scrape. `codes` are the aged account
/// codes ([`crate::AGED_ACCOUNTS`] via the caller); the rest are read from the
/// accounts cache and the recorded-run tables.
pub async fn financial_metrics(
    conn: &mut PgConnection,
    aged_codes: &[u16],
    now: Timestamp,
) -> Result<FinancialMetrics, LedgerError> {
    let now_micros = now.as_micros();
    Ok(FinancialMetrics {
        suspense: net_balances(conn, SUSPENSE_CODES).await?,
        escrow: net_balances(conn, ESCROW_CODES).await?,
        clearing: clearing_ageing(conn, aged_codes, now_micros).await?,
        open_disputes: open_disputes(conn).await?,
        verify: last_verification(conn, now_micros).await?,
        checkpoint_age_seconds: checkpoint_age(conn, now_micros).await?,
    })
}

/// Net balance (credits − debits) by currency for the given account codes,
/// from the cached totals on `accounts`. O(accounts with those codes).
async fn net_balances(
    conn: &mut PgConnection,
    codes: &[i16],
) -> Result<Vec<CurrencyBalance>, LedgerError> {
    let rows = sqlx::query(
        "SELECT currency,
                coalesce(sum(credits_total - debits_total), 0)::bigint AS net
           FROM accounts
          WHERE code = ANY($1)
          GROUP BY currency
          ORDER BY currency",
    )
    .bind(codes)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    rows.iter()
        .map(|row| {
            Ok(CurrencyBalance {
                currency: row.try_get("currency").map_err(db)?,
                minor: row.try_get("net").map_err(db)?,
            })
        })
        .collect()
}

/// Per code: how many sub-accounts are open (balance non-zero) and the age of
/// the oldest, using the same open-item definition as the ageing report.
async fn clearing_ageing(
    conn: &mut PgConnection,
    codes: &[u16],
    now_micros: i64,
) -> Result<Vec<ClearingAge>, LedgerError> {
    let codes: Vec<i16> = codes
        .iter()
        .map(|c| i16::try_from(*c).map_err(storage))
        .collect::<Result<_, _>>()?;
    let rows = sqlx::query(
        "SELECT a.code,
                count(*) AS open_items,
                (extract(epoch FROM min(opened.first_posted)) * 1000000)::bigint AS oldest_micros
           FROM accounts a
           CROSS JOIN LATERAL (
                SELECT min(e.recorded_time) AS first_posted
                  FROM journal_lines l
                  JOIN journal_entries e ON e.id = l.entry_id
                 WHERE l.account_id = a.id
           ) opened
          WHERE a.code = ANY($1)
            AND a.debits_total <> a.credits_total
          GROUP BY a.code
          ORDER BY a.code",
    )
    .bind(&codes)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    rows.iter()
        .map(|row| {
            let code: i16 = row.try_get("code").map_err(db)?;
            let open_items: i64 = row.try_get("open_items").map_err(db)?;
            let oldest: i64 = row.try_get("oldest_micros").map_err(db)?;
            Ok(ClearingAge {
                code: u16::try_from(code).map_err(storage)?,
                open_items,
                oldest_age_seconds: (now_micros.saturating_sub(oldest).max(0)) / 1_000_000,
            })
        })
        .collect()
}

/// Open offline disputes by reason: the unresolved conflicts and over-limit
/// cases an operator still has to decide.
async fn open_disputes(conn: &mut PgConnection) -> Result<Vec<OpenDisputes>, LedgerError> {
    let rows = sqlx::query(
        "SELECT reason, count(*) AS open
           FROM offline_disputes
          WHERE status = 'open'
          GROUP BY reason
          ORDER BY reason",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    rows.iter()
        .map(|row| {
            Ok(OpenDisputes {
                reason: row.try_get("reason").map_err(db)?,
                open: row.try_get("open").map_err(db)?,
            })
        })
        .collect()
}

/// The most recent verification run's outcome and age, or `None` if none has
/// run yet.
async fn last_verification(
    conn: &mut PgConnection,
    now_micros: i64,
) -> Result<Option<VerifyStatus>, LedgerError> {
    let row = sqlx::query(
        "SELECT result,
                (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_micros
           FROM verification_runs
          ORDER BY id DESC
          LIMIT 1",
    )
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let result: String = row.try_get("result").map_err(db)?;
    let finished: i64 = row.try_get("finished_micros").map_err(db)?;
    Ok(Some(VerifyStatus {
        clean: result == "clean",
        age_seconds: (now_micros.saturating_sub(finished).max(0)) / 1_000_000,
    }))
}

/// Age of the newest checkpoint in seconds, or `None` if none exists yet.
async fn checkpoint_age(
    conn: &mut PgConnection,
    now_micros: i64,
) -> Result<Option<i64>, LedgerError> {
    let newest: Option<i64> = sqlx::query(
        "SELECT (extract(epoch FROM max(at)) * 1000000)::bigint AS at_micros FROM checkpoints",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(db)?
    .try_get("at_micros")
    .map_err(db)?;
    Ok(newest.map(|at| (now_micros.saturating_sub(at).max(0)) / 1_000_000))
}
