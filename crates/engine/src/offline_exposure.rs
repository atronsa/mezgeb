//! Offline / escrow exposure report (step 3.05).
//!
//! How much money the platform has at stake because of offline payments, read
//! as one consistent snapshot. It reuses the ledger's own balances and the
//! offline operational records (ADR-0010, ADR-0019) — it does not re-derive
//! any accounting of its own. Three distinct, non-overlapping measures, so no
//! amount is counted twice:
//!
//! - **Escrow held** — the balance of the offline-escrow control account
//!   (2050): customer money moved out of a wallet and reserved for one
//!   voucher, not yet spent through a settled receipt nor returned on expiry.
//!   This is money already in the ledger.
//! - **Awaiting synchronisation** — receipts uploaded but not yet settled,
//!   held back because an earlier receipt in the chain has not arrived
//!   (`waiting_for_gap`). These are offline transactions the ledger knows
//!   about but has **not** posted, so they are not part of escrow held; when
//!   they settle they will draw it down.
//! - **Unrecovered losses** — the balance of the offline-loss account (5030):
//!   late receipts the payer's wallet could not cover, advanced from the
//!   platform's own money and not yet repaid. It equals the unpaid shortfalls
//!   (ADR-0019, E29/E30), the operational record of the same money.
//!
//! The cutoff is the snapshot's own moment: every figure is the committed
//! state as of [`OfflineExposure::as_of`], read in one `REPEATABLE READ`,
//! `READ ONLY` transaction, so the ledger balances and the operational records
//! cannot shift against each other mid-report.

use std::collections::BTreeMap;

use mezgeb_core::{Currency, LedgerError, Timestamp};
use sqlx::{Connection, PgConnection, Row};

use crate::rows::{db, storage};

/// A set of pending items of one kind: how many, and how much per currency.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pending {
    pub count: i64,
    pub amount: BTreeMap<Currency, i64>,
}

/// The platform's offline / escrow exposure at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineExposure {
    /// The snapshot's moment: every figure is the state committed by here.
    pub as_of: Timestamp,
    /// Money reserved in offline escrow (2050) and not yet spent or returned,
    /// per currency — the ledger's escrow control balance.
    pub escrow_held: BTreeMap<Currency, i64>,
    /// Vouchers still holding escrow (status `active`, `grace` or `frozen`).
    pub live_vouchers: i64,
    /// Receipts uploaded but not yet settled (waiting on an earlier receipt):
    /// offline transactions awaiting synchronisation. Not yet posted, so not
    /// part of `escrow_held`.
    pub awaiting_sync: Pending,
    /// Offline settlement losses advanced from the platform's own money
    /// (5030) and not yet recovered, per currency.
    pub unrecovered_losses: BTreeMap<Currency, i64>,
    /// The unpaid shortfalls those losses correspond to; its `amount` equals
    /// `unrecovered_losses` (5030 ↔ shortfall records).
    pub unpaid_shortfalls: Pending,
    /// Frozen vouchers with a dispute still open.
    pub open_disputes: i64,
}

fn currency_of(code: &str) -> Result<Currency, LedgerError> {
    Currency::from_code(code).map_err(|_| storage(format!("unknown currency {code:?}")))
}

/// Sums an `(currency, amount)` query into a per-currency map, dropping zeros.
async fn money_by_currency(
    conn: &mut PgConnection,
    sql: &str,
) -> Result<BTreeMap<Currency, i64>, LedgerError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_all(conn)
        .await
        .map_err(db)?;
    let mut map = BTreeMap::new();
    for row in &rows {
        let code: String = row.try_get("currency").map_err(db)?;
        let amount: i64 = row.try_get("amount").map_err(db)?;
        if amount != 0 {
            map.insert(currency_of(&code)?, amount);
        }
    }
    Ok(map)
}

/// Counts and sums an `(currency, count, amount)` query into a [`Pending`].
async fn pending(conn: &mut PgConnection, sql: &str) -> Result<Pending, LedgerError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_all(conn)
        .await
        .map_err(db)?;
    let mut out = Pending::default();
    for row in &rows {
        let code: String = row.try_get("currency").map_err(db)?;
        out.count += row.try_get::<i64, _>("count").map_err(db)?;
        let amount: i64 = row.try_get("amount").map_err(db)?;
        if amount != 0 {
            out.amount.insert(currency_of(&code)?, amount);
        }
    }
    Ok(out)
}

/// The offline / escrow exposure now, as one consistent snapshot.
pub async fn offline_exposure(conn: &mut PgConnection) -> Result<OfflineExposure, LedgerError> {
    let mut tx = conn.begin().await.map_err(db)?;
    // One snapshot: the ledger balances and the operational records are read
    // at the same point, and nothing here writes.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(db)?;

    let as_of: i64 = sqlx::query_scalar("SELECT (extract(epoch FROM now()) * 1000000)::bigint")
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;

    let escrow_held = money_by_currency(
        &mut tx,
        "SELECT currency, coalesce(sum(credits_total - debits_total), 0)::bigint AS amount
           FROM accounts WHERE code = 2050 GROUP BY currency",
    )
    .await?;
    let unrecovered_losses = money_by_currency(
        &mut tx,
        "SELECT currency, coalesce(sum(debits_total - credits_total), 0)::bigint AS amount
           FROM accounts WHERE code = 5030 GROUP BY currency",
    )
    .await?;

    let live_vouchers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM vouchers WHERE status IN ('active', 'grace', 'frozen')",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    let open_disputes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM offline_disputes WHERE status = 'open'")
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;

    let awaiting_sync = pending(
        &mut tx,
        "SELECT currency, count(*)::bigint AS count, coalesce(sum(amount_minor), 0)::bigint AS amount
           FROM offline_receipts WHERE outcome = 'waiting_for_gap' GROUP BY currency",
    )
    .await?;
    let unpaid_shortfalls = pending(
        &mut tx,
        "SELECT currency, count(*)::bigint AS count, coalesce(sum(amount_minor), 0)::bigint AS amount
           FROM offline_shortfalls WHERE repaid_entry_id IS NULL GROUP BY currency",
    )
    .await?;

    tx.commit().await.map_err(db)?;
    Ok(OfflineExposure {
        as_of: Timestamp::from_micros(as_of),
        escrow_held,
        live_vouchers,
        awaiting_sync,
        unrecovered_losses,
        unpaid_shortfalls,
        open_disputes,
    })
}
