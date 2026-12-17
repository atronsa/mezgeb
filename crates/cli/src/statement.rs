//! `mezgeb-cli statement`: an account statement, exported to CSV (step 3.05).
//!
//! ```text
//! mezgeb-cli statement ACCOUNT [--from TIME] [--to TIME] [--out FILE]
//! ```
//!
//! `ACCOUNT` is a chart reference (`2010:cust-abebe`) or an account ID. The
//! window is `[from, to)` by recording time: it opens at the beginning of the
//! ledger and ends now, unless `--from`/`--to` give RFC 3339 times. The
//! statement is written to `--out` as CSV, or to standard output.
//!
//! It is the general ledger of one account (step 2.07), rendered: an opening
//! balance, every line in posting order with the running balance after it, and
//! a closing balance — so it reconciles to the ledger by construction
//! (ADR-0025). Connect as `mezgeb_readonly` or `mezgeb_verifier`: it only reads.

use std::fmt::Write as _;
use std::path::PathBuf;

use mezgeb_core::{AccountId, Currency, Money, Timestamp};
use mezgeb_engine::{GeneralLedgerLine, account_by_reference, general_ledger};
use sqlx::PgConnection;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub const USAGE: &str = "       mezgeb-cli statement ACCOUNT [--from TIME] [--to TIME] \
     [--out FILE] [--database-url URL]";

/// A parsed `statement` command. The window bounds are resolved to inception
/// and now when absent, in [`run`], so the parse stays deterministic.
#[derive(Debug, PartialEq, Eq)]
pub struct StatementCommand {
    pub account: String,
    pub from: Option<Timestamp>,
    pub to: Option<Timestamp>,
    pub out: Option<PathBuf>,
}

/// Parses the words after `statement`. `--database-url` is taken out by the
/// caller.
pub fn parse(args: &[String]) -> Result<StatementCommand, String> {
    let usage = || format!("usage:\n{USAGE}");
    let mut account: Option<String> = None;
    let mut from = None;
    let mut to = None;
    let mut out = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--from" => from = Some(parse_time(args.next().ok_or("--from needs a time")?)?),
            "--to" => to = Some(parse_time(args.next().ok_or("--to needs a time")?)?),
            "--out" => out = Some(PathBuf::from(args.next().ok_or("--out needs a file")?)),
            other if other.starts_with("--") => {
                return Err(format!("unknown argument {other:?}\n{}", usage()));
            }
            positional => {
                if account.is_some() {
                    return Err(format!("statement takes one account\n{}", usage()));
                }
                account = Some(positional.to_owned());
            }
        }
    }
    let account = account.ok_or_else(|| format!("statement needs an account\n{}", usage()))?;
    Ok(StatementCommand {
        account,
        from,
        to,
        out,
    })
}

/// Runs the command: build the statement and write it to the file or return
/// it. The boolean is always `true` — there is no failure mode short of an
/// error (a missing account is one).
pub async fn run(
    conn: &mut PgConnection,
    command: StatementCommand,
) -> Result<(String, bool), String> {
    let from = command.from.unwrap_or(Timestamp::from_micros(0));
    let to = command.to.unwrap_or_else(crate::now);
    let account = resolve(conn, &command.account).await?;
    let ledger = general_ledger(conn, account, from, to)
        .await
        .map_err(|e| format!("cannot build the statement: {e}"))?;
    let currency = ledger.account.currency();
    let money = |minor: i64| Money::from_minor(minor, currency).to_decimal_string();
    let csv = render_csv(
        currency,
        ledger.from,
        ledger.to,
        ledger.opening_balance,
        &ledger.lines,
        ledger.closing_balance,
    );
    let summary = format!(
        "statement for {} ({}): {} to {}, opening {}, {} lines, closing {}\n",
        ledger.account.reference(),
        currency.code(),
        format_time(ledger.from),
        format_time(ledger.to),
        money(ledger.opening_balance),
        ledger.lines.len(),
        money(ledger.closing_balance),
    );
    match command.out {
        Some(path) => {
            std::fs::write(&path, csv)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            Ok((format!("{summary}written to {}\n", path.display()), true))
        }
        None => Ok((csv, true)),
    }
}

/// An account by ID or by chart reference.
async fn resolve(conn: &mut PgConnection, account: &str) -> Result<AccountId, String> {
    if let Ok(id) = account.parse::<AccountId>() {
        return Ok(id);
    }
    match account_by_reference(conn, account).await {
        Ok(Some(found)) => Ok(found.id()),
        Ok(None) => Err(format!("no account {account:?}")),
        Err(e) => Err(format!("cannot look up {account:?}: {e}")),
    }
}

/// The statement as CSV: a header row, an `opening` row, one `line` row per
/// ledger line (the running balance is on the account's normal side), and a
/// `closing` row. No field here contains a comma or quote, so none is quoted.
fn render_csv(
    currency: Currency,
    from: Timestamp,
    to: Timestamp,
    opening: i64,
    lines: &[GeneralLedgerLine],
    closing: i64,
) -> String {
    let money = |minor: i64| Money::from_minor(minor, currency).to_decimal_string();
    let mut csv = String::from("kind,sequence,recorded_at,entry,side,amount,balance\n");
    // `writeln!` into a `String` cannot fail; the result is ignored on purpose.
    let _ = writeln!(csv, "opening,,{},,,,{}", format_time(from), money(opening));
    for line in lines {
        let _ = writeln!(
            csv,
            "line,{},{},{},{},{},{}",
            line.sequence,
            format_time(line.recorded_at),
            line.entry,
            line.side.as_str(),
            money(line.amount),
            money(line.balance),
        );
    }
    let _ = writeln!(csv, "closing,,{},,,,{}", format_time(to), money(closing));
    csv
}

/// Parses an RFC 3339 time, as the API does.
fn parse_time(text: &str) -> Result<Timestamp, String> {
    let time =
        OffsetDateTime::parse(text, &Rfc3339).map_err(|_| format!("{text:?} is not a time"))?;
    i64::try_from(time.unix_timestamp_nanos() / 1_000)
        .map(Timestamp::from_micros)
        .map_err(|_| format!("{text:?} is out of range"))
}

/// Formats a time as RFC 3339 in UTC, as the API does.
fn format_time(time: Timestamp) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(time.as_micros()) * 1_000)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_account_and_window() {
        assert_eq!(
            parse(&args(&["2010:cust-abebe"])),
            Ok(StatementCommand {
                account: "2010:cust-abebe".into(),
                from: None,
                to: None,
                out: None,
            })
        );
        let parsed = parse(&args(&[
            "1010",
            "--from",
            "2026-11-01T00:00:00Z",
            "--to",
            "2026-12-01T00:00:00Z",
            "--out",
            "nov.csv",
        ]))
        .expect("parses");
        assert_eq!(parsed.account, "1010");
        assert_eq!(
            parsed.from,
            Some(parse_time("2026-11-01T00:00:00Z").expect("t"))
        );
        assert_eq!(
            parsed.to,
            Some(parse_time("2026-12-01T00:00:00Z").expect("t"))
        );
        assert_eq!(parsed.out, Some(PathBuf::from("nov.csv")));
    }

    #[test]
    fn refuses_bad_arguments() {
        assert!(parse(&args(&[])).is_err());
        assert!(parse(&args(&["1010", "2020"])).is_err());
        assert!(parse(&args(&["1010", "--from", "yesterday"])).is_err());
        assert!(parse(&args(&["1010", "--to"])).is_err());
        assert!(parse(&args(&["1010", "--who"])).is_err());
    }

    #[test]
    fn renders_opening_lines_and_closing() {
        let when = Timestamp::from_micros(1_762_000_000_000_000);
        let entry = "0193f8a0-0000-7000-8000-000000000001";
        let line =
            |sequence: u64, side: mezgeb_core::Side, amount: i64, balance: i64| GeneralLedgerLine {
                entry: entry.parse().expect("entry"),
                sequence,
                recorded_at: when,
                side,
                amount,
                balance,
            };
        let lines = vec![
            line(10, mezgeb_core::Side::Credit, 10_000, 10_000),
            line(11, mezgeb_core::Side::Debit, 2_500, 7_500),
        ];
        let csv = render_csv(
            Currency::ETB,
            Timestamp::from_micros(0),
            Timestamp::from_micros(1_762_500_000_000_000),
            0,
            &lines,
            7_500,
        );
        let rows: Vec<&str> = csv.lines().collect();
        assert_eq!(
            rows[0],
            "kind,sequence,recorded_at,entry,side,amount,balance"
        );
        assert!(rows[1].starts_with("opening,,"));
        assert!(rows[1].ends_with(",0.00"));
        assert_eq!(
            rows[2],
            format!("line,10,{},{entry},credit,100.00,100.00", format_time(when))
        );
        assert!(rows[3].contains(",debit,25.00,75.00"));
        assert!(rows[4].starts_with("closing,,"));
        assert!(rows[4].ends_with(",75.00"));
    }
}
