//! Historical replay and migration verification (step 3.14, ADR-0036/0037).
//!
//! `mezgeb-cli import` reads a legacy ledger snapshot and replays it into Mezgeb:
//! each legacy transaction is posted through the posting template the step-3.13
//! mapping (`migration/transaction-map.toml`) assigns its type, with an
//! idempotency key **derived from the original transaction id**
//! (`legacy:<ledger>:<id>`) and its **original timestamp preserved as the entry's
//! event time**. Because the keys are stable, replaying twice is a no-op the
//! second time: the engine returns the first entry for each key (ADR-0008), so
//! balances are identical.
//!
//! It then builds a **per-account comparison report**: the Mezgeb balance of
//! every account the snapshot declares, against the legacy balance. A difference
//! is only acceptable if it is **explained** — the net effect of transactions
//! that were deliberately not replayed as client postings (types the mapping
//! resolves to an engine subsystem, an operator tool, a reversal, or that the
//! engine refused because the history violates a current invariant). Those land
//! in an **exceptions log**, each with its cause; they are never faked. The run
//! succeeds only when every account matches or is explained, and the replayed
//! fee-revenue total matches the legacy total (roadmap 3.14 §5, §7).
//!
//! It opens accounts and posts, so it connects as `mezgeb_app`. The migration
//! client that owns the postings must already exist (an admin concern); the
//! importer looks it up by name (`--client`, default `migration`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use mezgeb_core::{
    Account, AccountCode, AccountId, Chart, EntryDraft, EntryId, IdempotencyKey, Money, Side,
    Timestamp,
};
use mezgeb_engine::{
    PostOptions, PostRequest, account_by_reference, client_by_name, entry_record_by_key,
    get_account, open_account_keyed, post_entry_with,
};
use mezgeb_ops::{OperationRequest, TemplateRegistry};
use sqlx::PgConnection;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

pub const USAGE: &str = "       mezgeb-cli import --snapshot FILE --chart FILE \
                         [--mapping FILE] [--client NAME] [--report FILE] [--database-url URL]";

/// A parsed `import` command.
#[derive(Debug, PartialEq, Eq)]
pub struct ImportCommand {
    /// The legacy ledger snapshot to replay.
    pub snapshot: PathBuf,
    /// The chart the accounts are opened from.
    pub chart: PathBuf,
    /// The legacy→Mezgeb transaction mapping (step 3.13).
    pub mapping: PathBuf,
    /// The migration client that owns the postings. Default `migration`.
    pub client: String,
    /// Where to write the full comparison report; stdout gets a summary.
    pub report: Option<PathBuf>,
}

pub fn parse(rest: &[String]) -> Result<ImportCommand, String> {
    let mut snapshot = None;
    let mut chart = None;
    let mut mapping = PathBuf::from("migration/transaction-map.toml");
    let mut client = "migration".to_owned();
    let mut report = None;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--snapshot" => {
                snapshot = Some(PathBuf::from(args.next().ok_or("--snapshot needs a file")?));
            }
            "--chart" => chart = Some(PathBuf::from(args.next().ok_or("--chart needs a file")?)),
            "--mapping" => mapping = PathBuf::from(args.next().ok_or("--mapping needs a file")?),
            "--client" => client = args.next().ok_or("--client needs a name")?.clone(),
            "--report" => report = Some(PathBuf::from(args.next().ok_or("--report needs a file")?)),
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    Ok(ImportCommand {
        snapshot: snapshot.ok_or(format!("import needs --snapshot FILE\n{USAGE}"))?,
        chart: chart.ok_or(format!("import needs --chart FILE\n{USAGE}"))?,
        mapping,
        client,
        report,
    })
}

// -- The snapshot (what a source adapter produces) ------------------------

/// A legacy ledger snapshot, normalised by a source adapter into templates'
/// terms. The native adapter reads this shape directly from TOML; another
/// adapter would translate a different legacy export into the same shape.
#[derive(serde::Deserialize)]
struct Snapshot {
    /// The legacy ledger's name, used in every idempotency key.
    ledger: String,
    /// When the opening balances take effect (RFC 3339). Optional.
    opening_at: Option<String>,
    /// The opening-balance entry's lines (posted directly, once).
    #[serde(default)]
    opening: Vec<SnapshotLine>,
    /// The legacy transactions to replay.
    #[serde(default)]
    transaction: Vec<SnapshotTxn>,
    /// The legacy balance of each account, for the comparison (normal side, minor units).
    #[serde(default)]
    balance: Vec<LegacyBalance>,
    /// The legacy total of replayed fee revenue (account 4010), minor units.
    fee_revenue_total: Option<i64>,
}

#[derive(serde::Deserialize)]
struct SnapshotLine {
    account: String,
    side: String,
    amount: i64,
}

#[derive(serde::Deserialize)]
struct SnapshotTxn {
    /// The legacy transaction id — the idempotency anchor.
    id: String,
    /// The legacy transaction type — mapped to a template (step 3.13).
    r#type: String,
    /// The original time, preserved as the entry's event time (RFC 3339).
    at: String,
    /// Template role → account reference.
    #[serde(default)]
    accounts: BTreeMap<String, String>,
    /// Template amount name → minor units.
    #[serde(default)]
    amounts: BTreeMap<String, i64>,
    /// Template metadata the template requires (e.g. `channel`).
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    /// The legacy entry's actual lines. Used only to *explain* a transaction
    /// that is not replayed as a posting (a non-template resolution, or one the
    /// engine refuses): the net effect of these lines is the accepted gap.
    #[serde(default)]
    lines: Vec<SnapshotLine>,
}

#[derive(serde::Deserialize)]
struct LegacyBalance {
    account: String,
    amount: i64,
}

// -- The mapping (step 3.13) ----------------------------------------------

#[derive(serde::Deserialize)]
struct Mapping {
    map: Vec<MapEntry>,
}

#[derive(serde::Deserialize)]
struct MapEntry {
    legacy: String,
    resolution: String,
    template: Option<String>,
    notes: String,
}

// -- Helpers --------------------------------------------------------------

/// The four-digit code at the head of a reference (`"2010:cust-1"` → 2010).
fn reference_code(reference: &str) -> Result<AccountCode, String> {
    let head = reference.split(':').next().unwrap_or(reference);
    let raw: u16 = head
        .parse()
        .map_err(|_| format!("{reference:?} does not start with a four-digit code"))?;
    AccountCode::new(raw).map_err(|e| format!("{reference:?}: {e}"))
}

/// An account's normal side, from the chart (by the reference's code).
fn normal_side_of(chart: &Chart, reference: &str) -> Result<Side, String> {
    let code = reference_code(reference)?;
    chart
        .account(code)
        .map(|a| a.normal_side())
        .ok_or_else(|| format!("{reference:?}: code {code} is not in the chart"))
}

/// A line's effect on its account's normal-side balance: `+amount` on the
/// normal side, `-amount` on the other.
fn normal_effect(chart: &Chart, line: &SnapshotLine) -> Result<i64, String> {
    let side = Side::from_name(&line.side)
        .ok_or_else(|| format!("{:?}: side must be debit or credit", line.account))?;
    let normal = normal_side_of(chart, &line.account)?;
    Ok(if side == normal {
        line.amount
    } else {
        -line.amount
    })
}

fn parse_time(text: &str) -> Result<Timestamp, String> {
    let time =
        OffsetDateTime::parse(text, &Rfc3339).map_err(|_| format!("{text:?} is not a time"))?;
    i64::try_from(time.unix_timestamp_nanos() / 1_000)
        .map(Timestamp::from_micros)
        .map_err(|_| format!("{text:?} is out of range"))
}

/// Resolves a reference to an account id, opening the account if it is not there
/// yet. Opening is keyed on the reference, so a rerun reuses the same account.
async fn resolve_account(
    conn: &mut PgConnection,
    client: mezgeb_core::ClientId,
    chart: &Chart,
    ledger: &str,
    reference: &str,
) -> Result<AccountId, String> {
    if let Some(account) = account_by_reference(conn, reference)
        .await
        .map_err(|e| format!("cannot read {reference}: {e}"))?
    {
        return Ok(account.id());
    }
    let key = IdempotencyKey::new(format!("legacy:{ledger}:open:{reference}"))
        .map_err(|e| format!("cannot build the open key for {reference}: {e}"))?;
    let new_id = AccountId::from_uuid(Uuid::now_v7())
        .map_err(|e| format!("cannot mint an account id: {e}"))?;
    let opened = open_account_keyed(conn, client, &key, new_id, chart, reference)
        .await
        .map_err(|e| format!("cannot open {reference}: {e}"))?;
    Ok(opened.account().id())
}

/// An exception: a legacy transaction that was not replayed as a posting, with
/// its cause and the net normal-side effect it would have had per account (from
/// its declared lines), which is the gap the comparison then expects.
struct Exception {
    id: String,
    legacy_type: String,
    cause: String,
    /// reference → net normal-side effect (minor units).
    effect: BTreeMap<String, i64>,
}

fn money(minor: i64, currency: mezgeb_core::Currency) -> String {
    Money::from_minor(minor, currency).to_decimal_string()
}

// -- The run --------------------------------------------------------------

pub async fn run(
    conn: &mut PgConnection,
    command: ImportCommand,
) -> Result<(String, bool), String> {
    let chart_text = std::fs::read_to_string(&command.chart)
        .map_err(|e| format!("cannot read the chart {}: {e}", command.chart.display()))?;
    let chart = Chart::from_toml(&chart_text).map_err(|e| format!("bad chart: {e}"))?;
    let currency = chart.currency();

    let snapshot_text = std::fs::read_to_string(&command.snapshot).map_err(|e| {
        format!(
            "cannot read the snapshot {}: {e}",
            command.snapshot.display()
        )
    })?;
    let snapshot: Snapshot =
        toml::from_str(&snapshot_text).map_err(|e| format!("bad snapshot: {e}"))?;

    let mapping_text = std::fs::read_to_string(&command.mapping)
        .map_err(|e| format!("cannot read the mapping {}: {e}", command.mapping.display()))?;
    let mapping: Mapping =
        toml::from_str(&mapping_text).map_err(|e| format!("bad mapping: {e}"))?;
    let by_type: BTreeMap<&str, &MapEntry> =
        mapping.map.iter().map(|m| (m.legacy.as_str(), m)).collect();

    let client = client_by_name(conn, &command.client)
        .await
        .map_err(|e| format!("cannot look up the client {:?}: {e}", command.client))?
        .ok_or_else(|| {
            format!(
                "no migration client named {:?}; create it first (an admin task)",
                command.client
            )
        })?;
    let client_id = client.id;

    let registry = TemplateRegistry::standard();
    let options = PostOptions::default();
    let ledger = snapshot.ledger.as_str();

    let mut posted = 0u64;
    let mut replayed_already = 0u64;
    let mut exceptions: Vec<Exception> = Vec::new();

    // 1. The opening balances, posted directly as one entry, once.
    if !snapshot.opening.is_empty() {
        let key = IdempotencyKey::new(format!("legacy:{ledger}:opening"))
            .map_err(|e| format!("cannot build the opening key: {e}"))?;
        let at = match &snapshot.opening_at {
            Some(text) => Some(parse_time(text)?),
            None => None,
        };
        let mut draft = EntryDraft::default();
        for line in &snapshot.opening {
            let id = resolve_account(conn, client_id, &chart, ledger, &line.account).await?;
            let amount = Money::from_minor(line.amount, currency);
            let side = Side::from_name(&line.side).ok_or_else(|| {
                format!("opening {:?}: side must be debit or credit", line.account)
            })?;
            draft = match side {
                Side::Debit => draft.debit(id, amount),
                Side::Credit => draft.credit(id, amount),
            };
        }
        draft.event_time = at;
        draft
            .metadata
            .insert("migration".to_owned(), "opening".to_owned());
        let entry_id = EntryId::from_uuid(Uuid::now_v7())
            .map_err(|e| format!("cannot mint an entry id: {e}"))?;
        let outcome = post_entry_with(
            conn,
            PostRequest::new(entry_id, client_id, key, draft),
            &options,
        )
        .await
        .map_err(|e| format!("cannot post the opening balances: {e}"))?;
        if outcome.id() == entry_id {
            posted += 1;
        } else {
            replayed_already += 1;
        }
    }

    // 2. The transactions, in replay order (original time, then id).
    let mut txns: Vec<&SnapshotTxn> = snapshot.transaction.iter().collect();
    txns.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)));

    for txn in txns {
        let entry = by_type.get(txn.r#type.as_str()).ok_or_else(|| {
            format!(
                "legacy type {:?} (txn {}) has no mapping entry in {}",
                txn.r#type,
                txn.id,
                command.mapping.display()
            )
        })?;

        // A record of what this transaction would have done, for an exception.
        let effect_of = |chart: &Chart| -> Result<BTreeMap<String, i64>, String> {
            let mut effect: BTreeMap<String, i64> = BTreeMap::new();
            for line in &txn.lines {
                *effect.entry(line.account.clone()).or_default() += normal_effect(chart, line)?;
            }
            Ok(effect)
        };

        if entry.resolution != "template" {
            exceptions.push(Exception {
                id: txn.id.clone(),
                legacy_type: txn.r#type.clone(),
                cause: format!(
                    "not a client posting (resolution {}): {}",
                    entry.resolution, entry.notes
                ),
                effect: effect_of(&chart)?,
            });
            continue;
        }

        let template = entry
            .template
            .clone()
            .ok_or_else(|| format!("{:?} resolves to a template but names none", txn.r#type))?;

        // Idempotency anchor. If this legacy id is already posted, this is a
        // rerun of this transaction: skip it untouched (a second draft of a
        // lifecycle step such as withdrawal_request would wrongly fail
        // `require_new`, since the account now has activity). This is what makes
        // "replay twice gives an identical result" hold (§5).
        let key = IdempotencyKey::new(format!("legacy:{ledger}:{}", txn.id))
            .map_err(|e| format!("cannot build the key for {}: {e}", txn.id))?;
        if entry_record_by_key(conn, client_id, &key)
            .await
            .map_err(|e| format!("cannot look up {}: {e}", txn.id))?
            .is_some()
        {
            replayed_already += 1;
            continue;
        }

        // Resolve the roles' accounts (opening any that are new) into a view.
        let mut view: BTreeMap<AccountId, Account> = BTreeMap::new();
        let mut accounts: BTreeMap<String, AccountId> = BTreeMap::new();
        for (role, reference) in &txn.accounts {
            let id = resolve_account(conn, client_id, &chart, ledger, reference).await?;
            accounts.insert(role.clone(), id);
            if let Some(account) = get_account(conn, id)
                .await
                .map_err(|e| format!("cannot read account {id}: {e}"))?
            {
                view.insert(id, account);
            }
        }

        let amounts: BTreeMap<String, Money> = txn
            .amounts
            .iter()
            .map(|(name, minor)| (name.clone(), Money::from_minor(*minor, currency)))
            .collect();

        let request = OperationRequest {
            template: template.clone(),
            accounts,
            amounts,
            metadata: txn.metadata.clone(),
            event_time: Some(parse_time(&txn.at)?),
            refunds: None,
        };

        // Draft and post. A failure here means the history does not fit the
        // template or a current invariant (e.g. INV-8): record it, never fake it.
        let draft = match registry.draft(&request, &view) {
            Ok(draft) => draft,
            Err(e) => {
                exceptions.push(Exception {
                    id: txn.id.clone(),
                    legacy_type: txn.r#type.clone(),
                    cause: format!("the template refused it: {e}"),
                    effect: effect_of(&chart)?,
                });
                continue;
            }
        };
        let entry_id = EntryId::from_uuid(Uuid::now_v7())
            .map_err(|e| format!("cannot mint an entry id: {e}"))?;
        match post_entry_with(
            conn,
            PostRequest::new(entry_id, client_id, key, draft),
            &options,
        )
        .await
        {
            Ok(_) => posted += 1,
            Err(e) => exceptions.push(Exception {
                id: txn.id.clone(),
                legacy_type: txn.r#type.clone(),
                cause: format!("the ledger refused it: {e}"),
                effect: effect_of(&chart)?,
            }),
        }
    }

    // 3. The comparison. For each declared account: Mezgeb vs legacy, with the
    //    accepted gap being the net effect of the exceptions that touch it.
    let mut unexplained: BTreeMap<String, i64> = BTreeMap::new();
    for e in &exceptions {
        for (reference, effect) in &e.effect {
            *unexplained.entry(reference.clone()).or_default() += effect;
        }
    }

    let mut report = String::new();
    report.push_str(&format!(
        "# Migration replay report\n\nLedger: {ledger}\nClient: {} ({})\n\n",
        client.name, client_id
    ));
    report.push_str(&format!(
        "Replayed: {posted} posted, {replayed_already} already present (idempotent rerun), {} exception(s).\n\n",
        exceptions.len()
    ));

    report.push_str("## Per-account comparison\n\n");
    report.push_str("| Account | Legacy | Mezgeb | Explained gap | Status |\n");
    report.push_str("|---|---|---|---|---|\n");

    let mut references: BTreeSet<String> =
        snapshot.balance.iter().map(|b| b.account.clone()).collect();
    references.extend(unexplained.keys().cloned());
    let legacy_by_ref: BTreeMap<&str, i64> = snapshot
        .balance
        .iter()
        .map(|b| (b.account.as_str(), b.amount))
        .collect();

    let mut matched = 0u64;
    let mut explained = 0u64;
    let mut mismatched = 0u64;
    for reference in &references {
        let legacy = legacy_by_ref.get(reference.as_str()).copied();
        let mezgeb = account_by_reference(conn, reference)
            .await
            .map_err(|e| format!("cannot read {reference}: {e}"))?
            .map(|a| a.balance().amount())
            .unwrap_or(0);
        let gap = unexplained.get(reference).copied().unwrap_or(0);

        let Some(legacy) = legacy else {
            // An exception touched an account the snapshot did not declare a
            // balance for: we cannot confirm it, so it is a mismatch to review.
            report.push_str(&format!(
                "| {reference} | (not declared) | {} | {} | UNDECLARED |\n",
                money(mezgeb, currency),
                money(gap, currency)
            ));
            mismatched += 1;
            continue;
        };
        let expected = legacy - gap;
        let status = if mezgeb == expected {
            if gap == 0 {
                matched += 1;
                "match"
            } else {
                explained += 1;
                "explained"
            }
        } else {
            mismatched += 1;
            "MISMATCH"
        };
        report.push_str(&format!(
            "| {reference} | {} | {} | {} | {status} |\n",
            money(legacy, currency),
            money(mezgeb, currency),
            money(gap, currency)
        ));
    }

    // Fee-revenue total: the replayed payment-fee account (4010).
    let fee_mezgeb = account_by_reference(conn, "4010")
        .await
        .map_err(|e| format!("cannot read 4010: {e}"))?
        .map(|a| a.balance().amount())
        .unwrap_or(0);
    let fee_ok = match snapshot.fee_revenue_total {
        Some(expected) => fee_mezgeb == expected,
        None => true,
    };

    report.push_str("\n## Exceptions\n\n");
    if exceptions.is_empty() {
        report.push_str("None.\n");
    } else {
        for e in &exceptions {
            let effect: Vec<String> = e
                .effect
                .iter()
                .map(|(r, v)| format!("{r} {}", money(*v, currency)))
                .collect();
            report.push_str(&format!(
                "- {} [{}]: {} (effect: {})\n",
                e.id,
                e.legacy_type,
                e.cause,
                if effect.is_empty() {
                    "none declared".to_owned()
                } else {
                    effect.join(", ")
                }
            ));
        }
    }

    report.push_str("\n## Fee revenue (4010)\n\n");
    report.push_str(&format!(
        "Mezgeb {}{}\n",
        money(fee_mezgeb, currency),
        match snapshot.fee_revenue_total {
            Some(expected) => format!(
                ", legacy {} — {}",
                money(expected, currency),
                if fee_ok { "match" } else { "MISMATCH" }
            ),
            None => " (no legacy total to compare)".to_owned(),
        }
    ));

    let ok = mismatched == 0 && fee_ok;
    report.push_str(&format!(
        "\n## Result\n\n{} — {matched} matched, {explained} explained, {mismatched} unexplained; fee total {}.\n",
        if ok { "PASS" } else { "FAIL" },
        if fee_ok { "matches" } else { "does not match" }
    ));

    if let Some(path) = &command.report {
        std::fs::write(path, &report)
            .map_err(|e| format!("cannot write the report {}: {e}", path.display()))?;
    }

    let summary = format!(
        "replay {}: {posted} posted, {replayed_already} already present, {} exception(s); \
         {matched} matched, {explained} explained, {mismatched} unexplained; \
         fee total {}{}\n",
        if ok { "PASS" } else { "FAIL" },
        exceptions.len(),
        if fee_ok { "matches" } else { "MISMATCH" },
        command
            .report
            .as_ref()
            .map(|p| format!("; report written to {}", p.display()))
            .unwrap_or_default()
    );
    Ok((summary, ok))
}
