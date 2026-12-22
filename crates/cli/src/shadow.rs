//! Shadow-mode comparison job (step 3.15, ADR-0038).
//!
//! In shadow mode the old ledger stays authoritative and the client also
//! shadow-writes each posting to Mezgeb, asynchronously, through the intent
//! table and worker (client side — the user path never blocks on Mezgeb). This
//! job is Mezgeb's half: a repeatable, nightly **comparison** of the two ledgers
//! as of a settled cutoff — per-account balances and posting counts, plus the
//! fee-revenue total — that classifies every divergence so it can be triaged.
//!
//! It reads a "shadow report" the old ledger produced as of a cutoff `as_of`
//! (its per-account balances and counts, and its fee total), and compares it to
//! Mezgeb **as of the same cutoff** (`totals_at`, `line_count_at`, `fee_revenue`
//! over the window). Choosing a cutoff far enough back that the shadow backlog
//! has drained is what stops normal asynchronous lag from looking like a
//! discrepancy (a comparison window). Any remaining difference is a real
//! discrepancy, classified as a balance, count, fee, missing-in-new or
//! only-in-new divergence.
//!
//! It is read-only. With `--metrics FILE` it writes a Prometheus textfile the
//! discrepancy dashboard (observability/dashboards/mezgeb-shadow.json) and alert
//! rules read, so a nightly run surfaces on the same stack as the rest of 3.09.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use mezgeb_core::{AccountId, Chart, Currency, Money, Side, Timestamp};
use mezgeb_engine::{
    FeeWindow, account_by_reference, fee_revenue, line_count_at, list_accounts, totals_at,
};
use sqlx::PgConnection;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub const USAGE: &str = "       mezgeb-cli shadow-compare --legacy FILE --chart FILE \
                         [--as-of RFC3339] [--report FILE] [--metrics FILE] [--database-url URL]";

/// A parsed `shadow-compare` command.
#[derive(Debug, PartialEq, Eq)]
pub struct ShadowCommand {
    /// The old ledger's figures, as of its cutoff.
    pub legacy: PathBuf,
    /// The chart (for the money's currency and to resolve references).
    pub chart: PathBuf,
    /// Override the cutoff in the legacy file.
    pub as_of: Option<String>,
    /// Where to write the full discrepancy report; stdout gets a summary.
    pub report: Option<PathBuf>,
    /// Where to write a Prometheus textfile for the discrepancy dashboard.
    pub metrics: Option<PathBuf>,
}

pub fn parse(rest: &[String]) -> Result<ShadowCommand, String> {
    let mut legacy = None;
    let mut chart = None;
    let mut as_of = None;
    let mut report = None;
    let mut metrics = None;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--legacy" => legacy = Some(PathBuf::from(args.next().ok_or("--legacy needs a file")?)),
            "--chart" => chart = Some(PathBuf::from(args.next().ok_or("--chart needs a file")?)),
            "--as-of" => as_of = Some(args.next().ok_or("--as-of needs a time")?.clone()),
            "--report" => report = Some(PathBuf::from(args.next().ok_or("--report needs a file")?)),
            "--metrics" => {
                metrics = Some(PathBuf::from(args.next().ok_or("--metrics needs a file")?));
            }
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    Ok(ShadowCommand {
        legacy: legacy.ok_or(format!("shadow-compare needs --legacy FILE\n{USAGE}"))?,
        chart: chart.ok_or(format!("shadow-compare needs --chart FILE\n{USAGE}"))?,
        as_of,
        report,
        metrics,
    })
}

/// The old ledger's shadow report, as of a cutoff.
#[derive(serde::Deserialize)]
struct LegacyReport {
    /// The cutoff the figures are taken at (RFC 3339).
    as_of: String,
    /// The old ledger's fee-revenue total (account 4010), minor units.
    fee_revenue_total: Option<i64>,
    #[serde(default)]
    account: Vec<LegacyAccount>,
}

#[derive(serde::Deserialize)]
struct LegacyAccount {
    reference: String,
    /// Normal-side balance, minor units.
    balance: i64,
    /// Number of postings (journal lines) that touched the account.
    entries: i64,
}

/// How an account compared.
#[derive(PartialEq, Eq)]
enum Class {
    Match,
    Balance,
    Count,
    MissingInNew,
    OnlyInNew,
}

/// One account's comparison row.
struct Row {
    reference: String,
    old_balance: Option<i64>,
    new_balance: i64,
    old_count: Option<i64>,
    new_count: i64,
    class: Class,
}

impl Class {
    fn label(&self) -> &'static str {
        match self {
            Class::Match => "match",
            Class::Balance => "balance",
            Class::Count => "count",
            Class::MissingInNew => "missing_in_new",
            Class::OnlyInNew => "only_in_new",
        }
    }
}

fn parse_time(text: &str) -> Result<Timestamp, String> {
    let time =
        OffsetDateTime::parse(text, &Rfc3339).map_err(|_| format!("{text:?} is not a time"))?;
    i64::try_from(time.unix_timestamp_nanos() / 1_000)
        .map(Timestamp::from_micros)
        .map_err(|_| format!("{text:?} is out of range"))
}

fn money(minor: i64, currency: Currency) -> String {
    Money::from_minor(minor, currency).to_decimal_string()
}

/// Mezgeb's normal-side balance and posting count for an account reference, as
/// of `at`. `None` if the account does not exist.
async fn mezgeb_as_of(
    conn: &mut PgConnection,
    reference: &str,
    at: Timestamp,
) -> Result<Option<(i64, i64)>, String> {
    let Some(account) = account_by_reference(conn, reference)
        .await
        .map_err(|e| format!("cannot read {reference}: {e}"))?
    else {
        return Ok(None);
    };
    let (debits, credits) = totals_at(conn, account.id(), at)
        .await
        .map_err(|e| format!("cannot read {reference} totals: {e}"))?;
    let balance = match account.normal_side() {
        Side::Debit => debits - credits,
        Side::Credit => credits - debits,
    };
    let count = line_count_at(conn, account.id(), at)
        .await
        .map_err(|e| format!("cannot count {reference}: {e}"))?;
    Ok(Some((balance, count)))
}

pub async fn run(
    conn: &mut PgConnection,
    command: ShadowCommand,
    now: Timestamp,
) -> Result<(String, bool), String> {
    let chart_text = std::fs::read_to_string(&command.chart)
        .map_err(|e| format!("cannot read the chart {}: {e}", command.chart.display()))?;
    let chart = Chart::from_toml(&chart_text).map_err(|e| format!("bad chart: {e}"))?;
    let currency = chart.currency();

    let legacy_text = std::fs::read_to_string(&command.legacy).map_err(|e| {
        format!(
            "cannot read the legacy report {}: {e}",
            command.legacy.display()
        )
    })?;
    let legacy: LegacyReport =
        toml::from_str(&legacy_text).map_err(|e| format!("bad legacy report: {e}"))?;

    let as_of_text = command.as_of.as_ref().unwrap_or(&legacy.as_of);
    let at = parse_time(as_of_text)?;

    let declared: BTreeSet<&str> = legacy
        .account
        .iter()
        .map(|a| a.reference.as_str())
        .collect();

    let mut rows: Vec<Row> = Vec::new();
    let mut counts: BTreeMap<&'static str, u64> = BTreeMap::new();

    // 1. Every account the old ledger declares, compared to Mezgeb as of `at`.
    for account in &legacy.account {
        let found = mezgeb_as_of(conn, &account.reference, at).await?;
        let exists = found.is_some();
        let (m_balance, m_count) = found.unwrap_or((0, 0));
        let class = if !exists && (account.balance != 0 || account.entries != 0) {
            Class::MissingInNew
        } else if m_balance != account.balance {
            Class::Balance
        } else if m_count != account.entries {
            Class::Count
        } else {
            Class::Match
        };
        *counts.entry(class.label()).or_default() += 1;
        rows.push(Row {
            reference: account.reference.clone(),
            old_balance: Some(account.balance),
            new_balance: m_balance,
            old_count: Some(account.entries),
            new_count: m_count,
            class,
        });
    }

    // 2. Accounts with activity in Mezgeb the old ledger did not declare.
    let mut after: Option<AccountId> = None;
    loop {
        let page = list_accounts(conn, None, after, 500)
            .await
            .map_err(|e| format!("cannot list accounts: {e}"))?;
        let Some(last) = page.last() else { break };
        after = Some(last.id());
        let page_len = page.len();
        for account in &page {
            let reference = account.reference();
            if declared.contains(reference.as_str()) {
                continue;
            }
            let (debits, credits) = totals_at(conn, account.id(), at)
                .await
                .map_err(|e| format!("cannot read {reference} totals: {e}"))?;
            let count = line_count_at(conn, account.id(), at)
                .await
                .map_err(|e| format!("cannot count {reference}: {e}"))?;
            if count == 0 {
                continue; // no activity by the cutoff: nothing to compare
            }
            let balance = match account.normal_side() {
                Side::Debit => debits - credits,
                Side::Credit => credits - debits,
            };
            *counts.entry(Class::OnlyInNew.label()).or_default() += 1;
            rows.push(Row {
                reference,
                old_balance: None,
                new_balance: balance,
                old_count: None,
                new_count: count,
                class: Class::OnlyInNew,
            });
        }
        if page_len < 500 {
            break;
        }
    }

    // 3. The fee-revenue total, over the window up to the cutoff.
    let fee_mezgeb = *fee_revenue(
        conn,
        FeeWindow::Between {
            from: Timestamp::from_micros(0),
            to: at,
        },
    )
    .await
    .map_err(|e| format!("cannot read fee revenue: {e}"))?
    .total()
    .get(&currency)
    .unwrap_or(&0);
    let fee_divergent = legacy
        .fee_revenue_total
        .is_some_and(|legacy_total| legacy_total != fee_mezgeb);

    // -- Report ----------------------------------------------------------
    let compared = legacy.account.len();
    let divergences: u64 = counts
        .iter()
        .filter(|(k, _)| **k != "match")
        .map(|(_, n)| *n)
        .sum();
    let ok = divergences == 0 && !fee_divergent;

    let mut report = String::new();
    report.push_str(&format!(
        "# Shadow-mode comparison\n\nAs of: {as_of_text}\nAccounts compared: {compared}\n\n"
    ));
    report.push_str("## Discrepancies by class\n\n| Class | Accounts |\n|---|---|\n");
    for class in ["balance", "count", "missing_in_new", "only_in_new"] {
        report.push_str(&format!(
            "| {class} | {} |\n",
            counts.get(class).copied().unwrap_or(0)
        ));
    }
    report.push_str(&format!(
        "| fee_total | {} |\n",
        if fee_divergent { 1 } else { 0 }
    ));

    report.push_str("\n## Diverging accounts\n\n");
    let mut diverging = rows.iter().filter(|r| r.class != Class::Match).peekable();
    if diverging.peek().is_none() {
        report.push_str("None.\n");
    } else {
        report
            .push_str("| Account | Old balance | New balance | Old count | New count | Class |\n");
        report.push_str("|---|---|---|---|---|---|\n");
        for row in diverging {
            report.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} |\n",
                row.reference,
                row.old_balance
                    .map(|v| money(v, currency))
                    .unwrap_or_else(|| "—".into()),
                money(row.new_balance, currency),
                row.old_count
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "—".into()),
                row.new_count,
                row.class.label()
            ));
        }
    }

    report.push_str(&format!(
        "\n## Fee revenue (4010)\n\nNew {}{}\n",
        money(fee_mezgeb, currency),
        match legacy.fee_revenue_total {
            Some(total) => format!(
                ", old {} — {}",
                money(total, currency),
                if fee_divergent { "DIVERGES" } else { "match" }
            ),
            None => " (no old total to compare)".to_owned(),
        }
    ));

    report.push_str(&format!(
        "\n## Result\n\n{} — {divergences} diverging account(s); fee total {}.\n",
        if ok { "PASS" } else { "DISCREPANCIES" },
        if fee_divergent { "diverges" } else { "matches" }
    ));

    if let Some(path) = &command.report {
        std::fs::write(path, &report)
            .map_err(|e| format!("cannot write the report {}: {e}", path.display()))?;
    }

    if let Some(path) = &command.metrics {
        let mut m = String::new();
        m.push_str("# HELP mezgeb_shadow_discrepancies Accounts diverging between the old and new ledger, by class, at the last shadow comparison.\n");
        m.push_str("# TYPE mezgeb_shadow_discrepancies gauge\n");
        for class in ["balance", "count", "missing_in_new", "only_in_new"] {
            m.push_str(&format!(
                "mezgeb_shadow_discrepancies{{class=\"{class}\"}} {}\n",
                counts.get(class).copied().unwrap_or(0)
            ));
        }
        m.push_str("# HELP mezgeb_shadow_fee_divergence 1 if the fee-revenue total diverges from the old ledger, else 0.\n");
        m.push_str("# TYPE mezgeb_shadow_fee_divergence gauge\n");
        m.push_str(&format!(
            "mezgeb_shadow_fee_divergence {}\n",
            if fee_divergent { 1 } else { 0 }
        ));
        m.push_str("# HELP mezgeb_shadow_accounts_compared Accounts compared at the last shadow comparison.\n");
        m.push_str("# TYPE mezgeb_shadow_accounts_compared gauge\n");
        m.push_str(&format!("mezgeb_shadow_accounts_compared {compared}\n"));
        m.push_str("# HELP mezgeb_shadow_last_run_timestamp_seconds Unix time of the last shadow comparison.\n");
        m.push_str("# TYPE mezgeb_shadow_last_run_timestamp_seconds gauge\n");
        m.push_str(&format!(
            "mezgeb_shadow_last_run_timestamp_seconds {}\n",
            now.as_micros() / 1_000_000
        ));
        std::fs::write(path, &m)
            .map_err(|e| format!("cannot write the metrics {}: {e}", path.display()))?;
    }

    let summary = format!(
        "shadow-compare {}: {compared} compared, {divergences} diverging; fee total {}{}{}\n",
        if ok { "PASS" } else { "DISCREPANCIES" },
        if fee_divergent { "DIVERGES" } else { "matches" },
        command
            .report
            .as_ref()
            .map(|p| format!("; report {}", p.display()))
            .unwrap_or_default(),
        command
            .metrics
            .as_ref()
            .map(|p| format!("; metrics {}", p.display()))
            .unwrap_or_default(),
    );
    Ok((summary, ok))
}
