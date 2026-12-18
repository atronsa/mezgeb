//! Integrity queries over the stored ledger.
//!
//! The first version of the verification job (step 1.13 extends it): checks
//! that can be run at any time, for example after a crash, to prove that no
//! partial posting was left behind.

use sqlx::PgConnection;

/// Counts of everything that would mean a corrupted ledger. All zero means
/// the checks passed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IntegrityReport {
    /// Entries with fewer than 2 lines (INV-1, INV-4).
    pub entries_without_lines: i64,
    /// Entries whose debits and credits differ in some currency (INV-1).
    pub unbalanced_entries: i64,
    /// Accounts whose stored totals differ from the sum of their lines (INV-5).
    pub accounts_with_wrong_totals: i64,
    /// Currencies in which all debits differ from all credits (INV-2).
    pub unbalanced_currencies: i64,
    /// Reversals not matched 1:1 by a reversal_claims row, or claims with no
    /// matching reversal (INV-14, ADR-0024).
    pub reversal_claim_mismatches: i64,
    /// Idempotency records whose entry disagrees on client or key (INV-13): the
    /// composite foreign key that enforced this moved to the entry_ids registry
    /// as a simple key, so the agreement is re-checked here (ADR-0024 addendum).
    pub idempotency_entry_mismatches: i64,
    /// Logical accounts (one `(code, sub_account)` reference) whose physical
    /// shard rows are structurally broken: they disagree on an immutable
    /// attribute, or the shards are not the contiguous set `0..N` with a shard 0
    /// (ADR-0023). A non-sharded account is a set of one and always passes.
    pub sharded_account_inconsistencies: i64,
}

impl IntegrityReport {
    pub fn is_clean(&self) -> bool {
        *self == IntegrityReport::default()
    }
}

/// Runs every integrity query.
pub async fn integrity_report(conn: &mut PgConnection) -> Result<IntegrityReport, sqlx::Error> {
    let entries_without_lines = sqlx::query_scalar(
        "SELECT count(*) FROM journal_entries e
          WHERE (SELECT count(*) FROM journal_lines l WHERE l.entry_id = e.id) < 2",
    )
    .fetch_one(&mut *conn)
    .await?;
    let unbalanced_entries = sqlx::query_scalar(
        "SELECT count(*) FROM (
             SELECT entry_id FROM journal_lines
              GROUP BY entry_id, currency
             HAVING sum(CASE side WHEN 'debit' THEN amount ELSE -amount END) <> 0
         ) unbalanced",
    )
    .fetch_one(&mut *conn)
    .await?;
    let accounts_with_wrong_totals = sqlx::query_scalar(
        "SELECT count(*) FROM accounts a
          WHERE a.debits_total <> coalesce((SELECT sum(amount) FROM journal_lines l
                                             WHERE l.account_id = a.id AND l.side = 'debit'), 0)
             OR a.credits_total <> coalesce((SELECT sum(amount) FROM journal_lines l
                                              WHERE l.account_id = a.id AND l.side = 'credit'), 0)",
    )
    .fetch_one(&mut *conn)
    .await?;
    let unbalanced_currencies = sqlx::query_scalar(
        "SELECT count(*) FROM (
             SELECT currency FROM accounts GROUP BY currency
             HAVING sum(debits_total) <> sum(credits_total)
         ) unbalanced",
    )
    .fetch_one(&mut *conn)
    .await?;
    // INV-14, ADR-0024: every reversal is matched 1:1 by a reversal_claims row
    // (the non-partitioned global guard), in both directions.
    let reversal_claim_mismatches = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM journal_entries e
                  WHERE e.reverses_entry_id IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM reversal_claims c
                                     WHERE c.reverses_entry_id = e.reverses_entry_id
                                       AND c.entry_id = e.id))
              + (SELECT count(*) FROM reversal_claims c
                  WHERE NOT EXISTS (SELECT 1 FROM journal_entries e
                                     WHERE e.id = c.entry_id
                                       AND e.reverses_entry_id = c.reverses_entry_id))",
    )
    .fetch_one(&mut *conn)
    .await?;
    // INV-13, ADR-0024 addendum: a record and its entry agree on client and key.
    let idempotency_entry_mismatches = sqlx::query_scalar(
        "SELECT count(*) FROM idempotency_records r
           JOIN journal_entries e ON e.id = r.entry_id
          WHERE e.client_id <> r.client_id
             OR e.idempotency_key <> r.idempotency_key",
    )
    .fetch_one(&mut *conn)
    .await?;
    // ADR-0023: the shards of one logical account must agree on their immutable
    // attributes and form the contiguous set 0..N with a shard 0. Per-shard
    // INV-5/INV-6 and the per-currency INV-2 balance already hold for each shard
    // and across their sum, so no sharding-specific total check is needed here;
    // this is the structural integrity of the shard set itself.
    let sharded_account_inconsistencies = sqlx::query_scalar(
        "SELECT count(*) FROM (
             SELECT code, sub_account
               FROM accounts
              GROUP BY code, sub_account
             HAVING count(DISTINCT account_type) > 1
                 OR count(DISTINCT currency) > 1
                 OR count(DISTINCT name) > 1
                 OR count(DISTINCT allow_negative) > 1
                 OR min(shard) <> 0
                 OR max(shard) <> count(*) - 1
         ) broken",
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(IntegrityReport {
        entries_without_lines,
        unbalanced_entries,
        accounts_with_wrong_totals,
        unbalanced_currencies,
        reversal_claim_mismatches,
        idempotency_entry_mismatches,
        sharded_account_inconsistencies,
    })
}
