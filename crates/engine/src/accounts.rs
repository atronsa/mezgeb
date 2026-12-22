//! Accounts as the API needs them (step 2.07): opening an account once per
//! idempotency key, finding accounts, and an account's totals at a time.

use mezgeb_core::{
    Account, AccountCode, AccountId, Chart, ClientId, IdempotencyKey, LedgerError, Timestamp,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::rows::{ACCOUNT_COLUMNS, account_from_row, constraint_violation, db, storage};

/// What [`open_account_keyed`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// The account was opened by this request.
    New(Account),
    /// The same client already opened it with this key: the account as it
    /// is now.
    Repeated(Account),
}

impl Opened {
    pub fn account(&self) -> &Account {
        match self {
            Opened::New(a) | Opened::Repeated(a) => a,
        }
    }
}

/// The parts of a chart reference: `"1010"` or `"2010:cust-abebe"`.
fn split_reference(reference: &str) -> Option<(i16, Option<&str>)> {
    let (code, sub) = match reference.split_once(':') {
        Some((code, sub)) => (code, Some(sub)),
        None => (reference, None),
    };
    let code: u16 = code.parse().ok()?;
    let code = AccountCode::new(code).ok()?;
    Some((i16::try_from(code.value()).ok()?, sub))
}

async fn opened_with_key(
    conn: &mut PgConnection,
    client: ClientId,
    key: &IdempotencyKey,
) -> Result<Option<Account>, LedgerError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {ACCOUNT_COLUMNS} FROM accounts WHERE opened_by = $1 AND open_key = $2"
    )))
    .bind(client.as_uuid())
    .bind(key.as_str())
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    row.as_ref().map(account_from_row).transpose()
}

/// Opens an account for `reference`, once per `(client, key)`. A repeat with
/// the same key and reference returns the account; the same key for another
/// reference is `IdempotencyKeyReused`.
pub async fn open_account_keyed(
    conn: &mut PgConnection,
    client: ClientId,
    key: &IdempotencyKey,
    id: AccountId,
    chart: &Chart,
    reference: &str,
) -> Result<Opened, LedgerError> {
    let account = Account::open(id, chart, reference).map_err(LedgerError::Chart)?;
    let same = |existing: Account| {
        if existing.reference() == account.reference() {
            Ok(Opened::Repeated(existing))
        } else {
            Err(LedgerError::IdempotencyKeyReused)
        }
    };
    if let Some(existing) = opened_with_key(conn, client, key).await? {
        return same(existing);
    }
    let inserted = sqlx::query(
        "INSERT INTO accounts
             (id, code, sub_account, name, account_type, currency, status, allow_negative,
              opened_by, open_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(id.as_uuid())
    .bind(i16::try_from(account.code().value()).map_err(storage)?)
    .bind(account.sub_account())
    .bind(account.name())
    .bind(account.account_type().as_str())
    .bind(account.currency().code())
    .bind(account.status().as_str())
    .bind(account.allow_negative())
    .bind(client.as_uuid())
    .bind(key.as_str())
    .execute(&mut *conn)
    .await;
    match inserted {
        Ok(_) => {
            // A shardable account materialises its extra shards (no-op at the
            // default count of 1); shard 0 is `account`, inserted just above.
            open_extra_shards(conn, &account, shards_for(chart, reference)).await?;
            Ok(Opened::New(account))
        }
        Err(error) => match constraint_violation(&error) {
            // A concurrent request with the same key won.
            Some((code, constraint))
                if code == "23505" && constraint == "accounts_open_key_unique" =>
            {
                let existing = opened_with_key(conn, client, key)
                    .await?
                    .ok_or_else(|| storage("an account opened with this key disappeared"))?;
                same(existing)
            }
            Some((code, constraint))
                if code == "23505" && constraint == "accounts_reference_unique" =>
            {
                Err(LedgerError::DuplicateReference(account.reference()))
            }
            Some((code, constraint)) if code == "23505" && constraint == "accounts_pkey" => {
                Err(LedgerError::DuplicateAccount(id))
            }
            _ => Err(db(error)),
        },
    }
}

/// Materialises shards `1..shards` for a freshly opened shardable account
/// (ADR-0023). Shard 0 is the row the caller has already inserted — the account
/// it returns; the extra shards are ordinary zero-balance rows sharing its
/// reference, each with a database-minted id, so that a credit can later be
/// spread across them. A count of 1 (the default, every non-sharded account)
/// does nothing, so this is a no-op on the ordinary path.
///
/// The extra shards inherit the template's `allow_negative` unchanged: moving
/// the non-negative floor to the logical sum is the gated INV-8 change and is
/// not done here (ADR-0023). It is harmless meanwhile because no chart marks an
/// account shardable, so these rows are only ever created in tests.
pub(crate) async fn open_extra_shards(
    conn: &mut PgConnection,
    account: &Account,
    shards: u32,
) -> Result<(), LedgerError> {
    let code = i16::try_from(account.code().value()).map_err(storage)?;
    for shard in 1..shards {
        sqlx::query(
            // uuidv7 (PostgreSQL 18): account ids are v7, like every other
            // ledger id, so the row validates when it is later read back.
            "INSERT INTO accounts
                 (id, code, sub_account, name, account_type, currency, status,
                  allow_negative, shard)
             VALUES (uuidv7(), $1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(code)
        .bind(account.sub_account())
        .bind(account.name())
        .bind(account.account_type().as_str())
        .bind(account.currency().code())
        .bind(account.status().as_str())
        .bind(account.allow_negative())
        .bind(i16::try_from(shard).map_err(storage)?)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    }
    Ok(())
}

/// The shard count the chart gives an account reference, or 1 if the reference
/// does not resolve (the caller has already opened it, so it does).
pub(crate) fn shards_for(chart: &Chart, reference: &str) -> u32 {
    chart
        .resolve(reference)
        .map(|(template, _)| template.shards())
        .unwrap_or(1)
}

/// An account, by ID.
pub async fn get_account(
    conn: &mut PgConnection,
    id: AccountId,
) -> Result<Option<Account>, LedgerError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {ACCOUNT_COLUMNS} FROM accounts WHERE id = $1"
    )))
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    row.as_ref().map(account_from_row).transpose()
}

/// An account, by chart reference (`"1010"`, `"2010:cust-abebe"`). `None`
/// for a malformed reference too.
pub async fn account_by_reference(
    conn: &mut PgConnection,
    reference: &str,
) -> Result<Option<Account>, LedgerError> {
    let Some((code, sub)) = split_reference(reference) else {
        return Ok(None);
    };
    // Shard 0 is the canonical row for a reference (it is the whole account when
    // not sharded). Callers that need the logical balance of a sharded account
    // sum its shards; that logical read is a later step (ADR-0023).
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {ACCOUNT_COLUMNS} FROM accounts
          WHERE code = $1 AND sub_account IS NOT DISTINCT FROM $2 AND shard = 0"
    )))
    .bind(code)
    .bind(sub)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    row.as_ref().map(account_from_row).transpose()
}

/// Up to `limit` accounts after `after`, by ID. With `opened_by`, only the
/// accounts that client opened.
pub async fn list_accounts(
    conn: &mut PgConnection,
    opened_by: Option<ClientId>,
    after: Option<AccountId>,
    limit: i64,
) -> Result<Vec<Account>, LedgerError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {ACCOUNT_COLUMNS} FROM accounts
          WHERE ($1::uuid IS NULL OR opened_by = $1)
            AND ($2::uuid IS NULL OR id > $2)
          ORDER BY id LIMIT $3"
    )))
    .bind(opened_by.map(|c| c.as_uuid()))
    .bind(after.map(|a| a.as_uuid()))
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    rows.iter().map(account_from_row).collect()
}

/// An account's debit and credit totals from every entry recorded at or
/// before `time`.
///
/// INV-12 makes `recorded_time` strictly increase with the posting sequence, so
/// "recorded at or before `time`" is the same set as "sequence at or before the
/// newest entry by then". Each line stores the account's running totals right
/// after it (INV-6), so the answer is the totals on the account's newest line at
/// or before that sequence — one index-only lookup each, no scan or join
/// (step 3.02, move #2).
pub async fn totals_at(
    conn: &mut PgConnection,
    account: AccountId,
    time: Timestamp,
) -> Result<(i64, i64), LedgerError> {
    let Some(boundary) = boundary_seq(conn, time).await? else {
        // Nothing was posted by then, so every account was empty.
        return Ok((0, 0));
    };
    // The account's totals as stored on its newest line at or before the bound;
    // no such line means the account had no activity yet.
    let totals: Option<(i64, i64)> = sqlx::query_as(
        "SELECT debits_after, credits_after
           FROM journal_lines
          WHERE account_id = $1 AND entry_seq <= $2
          ORDER BY entry_seq DESC, line_no DESC
          LIMIT 1",
    )
    .bind(account.as_uuid())
    .bind(boundary)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    Ok(totals.unwrap_or((0, 0)))
}

/// The posting sequence of the newest entry recorded at or before `time`, the
/// shared "as of `time`" bound for point-in-time reads (INV-12 makes
/// `recorded_time` strictly increase with the sequence). `None` if nothing was
/// posted by then.
async fn boundary_seq(
    conn: &mut PgConnection,
    time: Timestamp,
) -> Result<Option<i64>, LedgerError> {
    sqlx::query_scalar(
        "SELECT sequence FROM journal_entries
          WHERE recorded_time <= timestamptz 'epoch' + $1::bigint * interval '1 microsecond'
          ORDER BY recorded_time DESC, sequence DESC
          LIMIT 1",
    )
    .bind(time.as_micros())
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)
}

/// How many journal lines have touched `account` at or before `time`: the
/// account's posting count for a point-in-time comparison (step 3.15). Counts
/// lines, so an entry that debits and credits the same account counts twice,
/// which matches how `totals_at` accumulates.
pub async fn line_count_at(
    conn: &mut PgConnection,
    account: AccountId,
    time: Timestamp,
) -> Result<i64, LedgerError> {
    let Some(boundary) = boundary_seq(conn, time).await? else {
        return Ok(0);
    };
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM journal_lines WHERE account_id = $1 AND entry_seq <= $2",
    )
    .bind(account.as_uuid())
    .bind(boundary)
    .fetch_one(&mut *conn)
    .await
    .map_err(db)?;
    Ok(count)
}

/// Who opened an account, if it was opened through a client.
pub async fn account_opener(
    conn: &mut PgConnection,
    account: AccountId,
) -> Result<Option<ClientId>, LedgerError> {
    let opener: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT opened_by FROM accounts WHERE id = $1")
            .bind(account.as_uuid())
            .fetch_optional(&mut *conn)
            .await
            .map_err(db)?;
    opener
        .flatten()
        .map(|id| ClientId::from_uuid(id).map_err(storage))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::split_reference;

    #[test]
    fn references_split_into_code_and_sub_account() {
        assert_eq!(split_reference("1010"), Some((1010, None)));
        assert_eq!(
            split_reference("2010:cust-abebe"),
            Some((2010, Some("cust-abebe")))
        );
        assert_eq!(split_reference("abc"), None);
        assert_eq!(split_reference("99"), None);
        assert_eq!(split_reference("7010"), None);
    }
}
