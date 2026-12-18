//! The client event stream (step 3.06, ADR-0026): a cursor read over the
//! transactional `outbox`.
//!
//! Each event is written in its entry's posting transaction, under the hash
//! chain-head lock ([`crate::tamper`]), so the `outbox` id — the delivery
//! cursor — is assigned in commit order. A reader that advances
//! `WHERE id > cursor ORDER BY id` therefore never skips a late-committing lower
//! id: a lower id is always an earlier commit, never still in flight. Gaps from
//! rolled-back transactions are harmless, because a gap never committed. This is
//! what makes at-least-once delivery lossless without a broker.

use mezgeb_core::{EntryId, LedgerError, Timestamp};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::rows::{db, entry_id, storage};

/// One event in the stream, as stored in the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// The delivery cursor: strictly increasing in commit order (ADR-0026).
    pub cursor: u64,
    /// A stable id for at-least-once consumers to deduplicate on.
    pub event_id: Uuid,
    /// `posted`, `reversed`, `refunded` or `adjusted` (ADR-0026).
    pub event_type: String,
    /// The entry this event reports.
    pub entry: EntryId,
    /// The hash-chain position of that entry, for an audit cross-check.
    pub chain_position: u64,
    /// The accounts the entry touched.
    pub account_ids: Vec<Uuid>,
    /// When the entry was recorded.
    pub recorded_at: Timestamp,
    /// The event body, as a JSON string.
    pub payload: String,
}

/// A page of the event stream, returned by [`events_after`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventPage {
    pub events: Vec<Event>,
    /// The cursor to pass as `after` for the next page, if more may remain.
    pub next: Option<u64>,
}

/// The largest page [`events_after`] will return, whatever larger `limit` asks.
pub const MAX_PAGE: i64 = 1000;

/// Deletes events recorded before `cutoff` — the retention horizon (ADR-0026).
///
/// Events are not deleted on delivery, so the horizon must be longer than the
/// slowest supported consumer's lag; a consumer that has not read past the
/// horizon loses the pruned events. Runs as the owner — the service role cannot
/// delete (the table is otherwise append-only). Returns how many were removed.
pub async fn prune_outbox(conn: &mut PgConnection, cutoff: Timestamp) -> Result<u64, LedgerError> {
    let deleted = sqlx::query(
        "DELETE FROM outbox
          WHERE recorded_at < timestamptz 'epoch' + $1::bigint * interval '1 microsecond'",
    )
    .bind(cutoff.as_micros())
    .execute(&mut *conn)
    .await
    .map_err(db)?
    .rows_affected();
    Ok(deleted)
}

/// Events with cursor greater than `after` (or from the start when `None`), in
/// commit order, up to `limit` (clamped to [`MAX_PAGE`]). With `account`, only
/// events that touched it — still in the one global order, so per-account
/// ordering is preserved (ADR-0026).
pub async fn events_after(
    conn: &mut PgConnection,
    after: Option<u64>,
    account: Option<Uuid>,
    limit: i64,
) -> Result<EventPage, LedgerError> {
    let after = match after {
        Some(a) => i64::try_from(a).map_err(storage)?,
        None => 0,
    };
    let limit = limit.clamp(1, MAX_PAGE);
    let rows = sqlx::query(
        "SELECT id, event_id, event_type, entry_id, chain_position, account_ids,
                payload::text AS payload,
                (extract(epoch FROM recorded_at) * 1000000)::bigint AS recorded_micros
           FROM outbox
          WHERE id > $1
            AND ($2::uuid IS NULL OR $2 = ANY(account_ids))
          ORDER BY id
          LIMIT $3",
    )
    .bind(after)
    .bind(account)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    let mut events = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: i64 = row.try_get("id").map_err(db)?;
        let position: i64 = row.try_get("chain_position").map_err(db)?;
        events.push(Event {
            cursor: u64::try_from(id).map_err(storage)?,
            event_id: row.try_get("event_id").map_err(db)?,
            event_type: row.try_get("event_type").map_err(db)?,
            entry: entry_id(row.try_get("entry_id").map_err(db)?)?,
            chain_position: u64::try_from(position).map_err(storage)?,
            account_ids: row.try_get("account_ids").map_err(db)?,
            recorded_at: Timestamp::from_micros(row.try_get("recorded_micros").map_err(db)?),
            payload: row.try_get("payload").map_err(db)?,
        });
    }
    // A full page may have more behind it; a short page is the end of the
    // stream as of now. The next cursor is the last one actually returned, so a
    // client never advances past an event it has not seen.
    let next = if events.len() as i64 == limit {
        events.last().map(|e| e.cursor)
    } else {
        None
    };
    Ok(EventPage { events, next })
}
