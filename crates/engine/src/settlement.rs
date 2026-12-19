//! Merchant settlement batches (step 3.07, ADR-0027): the database mechanics
//! the batch builder is made of.
//!
//! How a settlement is *booked* is an ops template (`crates/ops`), and the
//! builder itself — which drafts the hold and posts it — lives above this
//! layer. This module does only what needs the ledger's own tables and the
//! journal: it lists the merchants a cycle pays, reads the payable each is owed
//! **as of a cutoff** (so a payout is a function of committed history, not of
//! when the builder runs), and records what the builder did. It names no
//! template, so the engine stays ignorant of them.

use mezgeb_core::{AccountId, ClientId, Currency, EntryId, LedgerError, Timestamp};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// 2030: merchant balances.
const MERCHANT_BALANCE_CODE: i16 = 2030;

fn db(error: sqlx::Error) -> LedgerError {
    LedgerError::Storage(error.to_string())
}

fn bad(error: impl std::fmt::Display) -> LedgerError {
    LedgerError::Storage(error.to_string())
}

/// A merchant account a settlement cycle may pay.
#[derive(Debug, Clone)]
pub struct Merchant {
    /// The `2030:merch-…` account.
    pub account: AccountId,
    /// The client that owns it, which the payout is posted for.
    pub client: ClientId,
    /// Its `merch-…` sub-account reference.
    pub sub_account: String,
    /// The currency it is kept in.
    pub currency: Currency,
}

/// Every open merchant-balance account (chart 2030) on the canonical shard —
/// the accounts a settlement cycle pays, in sub-account order.
pub async fn merchants(conn: &mut PgConnection) -> Result<Vec<Merchant>, LedgerError> {
    let rows = sqlx::query(
        "SELECT id, opened_by, sub_account, currency
           FROM accounts
          WHERE code = $1 AND status = 'open' AND shard = 0 AND opened_by IS NOT NULL
          ORDER BY sub_account",
    )
    .bind(MERCHANT_BALANCE_CODE)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    rows.iter()
        .map(|row| {
            let account = AccountId::from_uuid(row.try_get("id").map_err(db)?).map_err(bad)?;
            let client = ClientId::from_uuid(row.try_get("opened_by").map_err(db)?).map_err(bad)?;
            let sub_account: Option<String> = row.try_get("sub_account").map_err(db)?;
            let currency: String = row.try_get("currency").map_err(db)?;
            Ok(Merchant {
                account,
                client,
                sub_account: sub_account.unwrap_or_default(),
                currency: Currency::from_code(&currency).map_err(bad)?,
            })
        })
        .collect()
}

/// What the merchant is owed as of `cutoff`: the net credit balance of its
/// account over entries recorded at or before `cutoff`, in minor units.
/// Positive is owed to the merchant. Deterministic — a function of committed
/// history, so a refund recorded after the cutoff is not in it, and the same
/// cutoff always gives the same figure.
pub async fn payable_as_of(
    conn: &mut PgConnection,
    account: AccountId,
    cutoff: Timestamp,
) -> Result<i64, LedgerError> {
    let payable: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(CASE l.side WHEN 'credit' THEN l.amount ELSE -l.amount END), 0)::bigint
           FROM journal_lines l JOIN journal_entries e ON e.id = l.entry_id
          WHERE l.account_id = $1
            AND e.recorded_time <= timestamptz 'epoch' + $2::bigint * interval '1 microsecond'",
    )
    .bind(account.as_uuid())
    .bind(cutoff.as_micros())
    .fetch_one(&mut *conn)
    .await
    .map_err(db)?;
    Ok(payable)
}

/// A batch the builder is recording, once its hold is posted.
#[derive(Debug, Clone)]
pub struct BatchRecord {
    /// A fresh id for the batch.
    pub id: Uuid,
    /// The `2030` merchant account it pays.
    pub merchant: AccountId,
    /// The settlement cycle, as `YYYY-MM-DD`.
    pub cycle: String,
    /// The instant up to which the payable was computed.
    pub cutoff: Timestamp,
    /// The net paid, in minor units (always > 0).
    pub payable: i64,
    /// The payout currency.
    pub currency: Currency,
    /// The `2040:stl-…` item the hold moved into.
    pub stl_account: AccountId,
    /// The hold entry.
    pub hold_entry: EntryId,
    /// When the builder recorded it.
    pub created_at: Timestamp,
}

/// Records a batch. At most one per `(merchant, cycle)`: a second call for the
/// same cycle inserts nothing and returns `false`, so the builder run twice
/// pays once. Returns `true` when this call inserted the batch.
pub async fn record_batch(
    conn: &mut PgConnection,
    batch: &BatchRecord,
) -> Result<bool, LedgerError> {
    let done = sqlx::query(
        "INSERT INTO settlement_batches
             (id, merchant, cycle, cutoff, payable, currency, stl_account, hold_entry,
              status, created_at)
         VALUES ($1, $2, $3::date,
                 timestamptz 'epoch' + $4::bigint * interval '1 microsecond',
                 $5, $6, $7, $8, 'held',
                 timestamptz 'epoch' + $9::bigint * interval '1 microsecond')
         ON CONFLICT (merchant, cycle) DO NOTHING",
    )
    .bind(batch.id)
    .bind(batch.merchant.as_uuid())
    .bind(&batch.cycle)
    .bind(batch.cutoff.as_micros())
    .bind(batch.payable)
    .bind(batch.currency.code())
    .bind(batch.stl_account.as_uuid())
    .bind(batch.hold_entry.as_uuid())
    .bind(batch.created_at.as_micros())
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(done.rows_affected() > 0)
}

/// Records the merchant postings a batch's payable netted over: one item per
/// journal line of the merchant account recorded at or before the cutoff,
/// signed so a credit owed to the merchant is positive. `ON CONFLICT` keeps it
/// idempotent, and a line already settled by another batch is left alone.
/// Returns how many items it inserted.
pub async fn record_items(
    conn: &mut PgConnection,
    batch_id: Uuid,
    merchant: AccountId,
    cutoff: Timestamp,
) -> Result<u64, LedgerError> {
    let done = sqlx::query(
        "INSERT INTO settlement_items (id, batch_id, entry_id, line_no, amount_minor, recorded_at)
         SELECT uuidv7(), $1, l.entry_id, l.line_no,
                CASE l.side WHEN 'credit' THEN l.amount ELSE -l.amount END,
                e.recorded_time
           FROM journal_lines l JOIN journal_entries e ON e.id = l.entry_id
          WHERE l.account_id = $2
            AND e.recorded_time <= timestamptz 'epoch' + $3::bigint * interval '1 microsecond'
         ON CONFLICT (entry_id, line_no) DO NOTHING",
    )
    .bind(batch_id)
    .bind(merchant.as_uuid())
    .bind(cutoff.as_micros())
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(done.rows_affected())
}

/// A batch still held, waiting for its payout to clear or bounce.
#[derive(Debug, Clone)]
pub struct HeldBatch {
    /// The batch id.
    pub id: Uuid,
    /// The `2030` merchant account it paid.
    pub merchant: AccountId,
    /// The merchant's `merch-…` sub-account reference.
    pub merchant_sub: String,
    /// The client that owns the merchant, which the outcome is posted for.
    pub client: ClientId,
    /// The `2040` account the hold moved into.
    pub stl_account: AccountId,
    /// The amount held, in minor units — the whole `2040` balance.
    pub payable: i64,
    /// The payout currency.
    pub currency: Currency,
}

/// Every batch of `cycle` still held, in sub-account order — the payouts whose
/// outcome a bank statement for the cycle decides.
pub async fn held_batches_for(
    conn: &mut PgConnection,
    cycle: &str,
) -> Result<Vec<HeldBatch>, LedgerError> {
    let rows = sqlx::query(
        "SELECT b.id, b.merchant, a.sub_account, a.opened_by, b.stl_account, b.payable, b.currency
           FROM settlement_batches b JOIN accounts a ON a.id = b.merchant
          WHERE b.status = 'held' AND b.cycle = $1::date
          ORDER BY a.sub_account",
    )
    .bind(cycle)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    rows.iter()
        .map(|row| {
            let sub: Option<String> = row.try_get("sub_account").map_err(db)?;
            let currency: String = row.try_get("currency").map_err(db)?;
            Ok(HeldBatch {
                id: row.try_get("id").map_err(db)?,
                merchant: AccountId::from_uuid(row.try_get("merchant").map_err(db)?)
                    .map_err(bad)?,
                merchant_sub: sub.unwrap_or_default(),
                client: ClientId::from_uuid(row.try_get("opened_by").map_err(db)?).map_err(bad)?,
                stl_account: AccountId::from_uuid(row.try_get("stl_account").map_err(db)?)
                    .map_err(bad)?,
                payable: row.try_get("payable").map_err(db)?,
                currency: Currency::from_code(&currency).map_err(bad)?,
            })
        })
        .collect()
}

/// Closes a held batch with its outcome: moves it to `status` (`sent` or
/// `failed`) and records the posting that did it. Forward-only from held, so a
/// batch is closed once; returns whether this call closed it.
pub async fn close_batch(
    conn: &mut PgConnection,
    id: Uuid,
    status: &str,
    outcome_entry: EntryId,
    closed_at: Timestamp,
) -> Result<bool, LedgerError> {
    let done = sqlx::query(
        "UPDATE settlement_batches
            SET status = $2, outcome_entry = $3,
                closed_at = timestamptz 'epoch' + $4::bigint * interval '1 microsecond'
          WHERE id = $1 AND status = 'held'",
    )
    .bind(id)
    .bind(status)
    .bind(outcome_entry.as_uuid())
    .bind(closed_at.as_micros())
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(done.rows_affected() > 0)
}

/// The customer-funds account (chart 1010), the bank side a payout is paid
/// from, on the canonical shard.
pub async fn customer_funds(conn: &mut PgConnection) -> Result<Option<AccountId>, LedgerError> {
    let id: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM accounts WHERE code = 1010 AND shard = 0 LIMIT 1")
            .fetch_optional(&mut *conn)
            .await
            .map_err(db)?;
    id.map(|id| AccountId::from_uuid(id).map_err(bad))
        .transpose()
}
