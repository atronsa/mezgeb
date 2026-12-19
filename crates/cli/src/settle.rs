//! The settlement batch builder (step 3.07, ADR-0027).
//!
//! For one cycle date, pay each merchant what it is owed as of the cutoff: debit
//! its `2030` balance into a fresh `2040` pending-settlement account (the
//! `settlement_hold.v1` template), then record the batch and the postings it
//! netted over. The cutoff is `cycle − hold_back_days`, so with the default of
//! one day a payment on the cycle's own day waits for the next cycle (T+1), and
//! a refund recorded after the cutoff is not paid this cycle — the payout is a
//! function of committed history (ADR-0027 §5).
//!
//! The builder is idempotent on `(merchant, cycle)`. The hold's idempotency key
//! is derived from the merchant and the cycle, so a rerun finds the hold already
//! posted and only makes sure its batch is recorded (the batch insert is
//! `ON CONFLICT DO NOTHING`): run twice and a merchant is paid once. The hold is
//! posted owned by the merchant's own client, so the settlement shows on the
//! merchant's ledger.
//!
//! It opens accounts and posts, so it connects as `mezgeb_app` — unlike the
//! read-only `recon` and `statement` jobs. The chart it opens the `2040`
//! account from is given with `--chart`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use mezgeb_core::{Account, AccountId, Chart, EntryId, IdempotencyKey, Money, Side, Timestamp};
use mezgeb_engine::{
    BatchRecord, EntryRecord, HeldBatch, PostOptions, PostRequest, close_batch, customer_funds,
    entry_record_by_key, get_account, held_batches_for, merchants, open_account_keyed,
    payable_as_of, post_entry_with, record_batch, record_items,
};
use mezgeb_ops::{OperationRequest, TemplateRegistry};
use sqlx::PgConnection;
use uuid::Uuid;

pub const USAGE: &str = "       mezgeb-cli settle --cycle YYYY-MM-DD --chart FILE \
                         [--hold-back-days N] [--minimum MINOR] [--database-url URL]";

/// The template that places a hold, and its roles and amount (ADR-0027).
const HOLD_TEMPLATE: &str = "settlement_hold.v1";
const SENT_TEMPLATE: &str = "settlement_sent.v1";
const FAILED_TEMPLATE: &str = "settlement_failed.v1";
const MERCHANT_ROLE: &str = "merchant_balance";
const PENDING_ROLE: &str = "pending_settlement";
const CUSTOMER_ROLE: &str = "customer_funds";
const AMOUNT: &str = "amount";

/// A parsed `settle` command.
#[derive(Debug, PartialEq, Eq)]
pub struct SettleCommand {
    /// The cycle (payout) date, `YYYY-MM-DD`.
    pub cycle: String,
    /// Days to hold back; the cutoff is `cycle − this`. Default 1 (T+1).
    pub hold_back_days: i64,
    /// A merchant owed at most this many minor units is not paid. Default 0.
    pub minimum: i64,
    /// The chart the `2040` pending-settlement account is opened from.
    pub chart: PathBuf,
}

pub fn parse(rest: &[String]) -> Result<SettleCommand, String> {
    let mut cycle = None;
    let mut hold_back_days = 1i64;
    let mut minimum = 0i64;
    let mut chart = None;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cycle" => cycle = Some(args.next().ok_or("--cycle needs a date")?.clone()),
            "--chart" => chart = Some(PathBuf::from(args.next().ok_or("--chart needs a file")?)),
            "--hold-back-days" => {
                hold_back_days = args
                    .next()
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|n| *n >= 1)
                    .ok_or("--hold-back-days needs a whole number of days (1 or more)")?;
            }
            "--minimum" => {
                minimum = args
                    .next()
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|n| *n >= 0)
                    .ok_or("--minimum needs a whole number of minor units (0 or more)")?;
            }
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    let cycle = cycle.ok_or(format!("settle needs --cycle YYYY-MM-DD\n{USAGE}"))?;
    let chart = chart.ok_or(format!("settle needs --chart FILE\n{USAGE}"))?;
    // Validate the date up front, so a bad one stops before any work.
    cutoff_micros(&cycle, hold_back_days)?;
    Ok(SettleCommand {
        cycle,
        hold_back_days,
        minimum,
        chart,
    })
}

/// Midnight UTC at `cycle`, held back `hold_back_days`, in microseconds. With
/// the default of one day the cutoff is the cycle's own midnight, so everything
/// recorded before the cycle day is paid and the cycle day itself waits (T+1).
fn cutoff_micros(cycle: &str, hold_back_days: i64) -> Result<i64, String> {
    let bad = || format!("--cycle must be a real date YYYY-MM-DD, got {cycle:?}");
    let [year, month, day] = cycle.split('-').collect::<Vec<_>>()[..] else {
        return Err(bad());
    };
    let year: i32 = year.parse().map_err(|_| bad())?;
    let month =
        time::Month::try_from(month.parse::<u8>().map_err(|_| bad())?).map_err(|_| bad())?;
    let day: u8 = day.parse().map_err(|_| bad())?;
    let date = time::Date::from_calendar_date(year, month, day).map_err(|_| bad())?;
    // Days from the Unix epoch (1970-01-01, Julian day 2 440 588) to midnight.
    let days = i64::from(date.to_julian_day()) - 2_440_588;
    let midnight = days * 86_400 * 1_000_000;
    Ok(midnight - (hold_back_days - 1) * 86_400 * 1_000_000)
}

/// The pending-settlement account reference for a merchant's cycle, unique per
/// `(merchant, cycle)` so each hold gets its own fresh `2040` account.
fn pending_reference(merchant_sub: &str, cycle: &str) -> String {
    format!("2040:stl-{}-{merchant_sub}", cycle.replace('-', ""))
}

/// The `2040` account a hold moved into and the amount it moved: the hold's one
/// credit line (`Cr pending_settlement`).
fn hold_outcome(record: &EntryRecord) -> Result<(AccountId, i64), String> {
    let credit = record
        .entry
        .lines()
        .iter()
        .find(|line| line.side() == Side::Credit)
        .ok_or("a settlement hold has no credit line")?;
    Ok((credit.account(), credit.amount().money().amount()))
}

/// Records a batch and, when the batch is new, its items. Idempotent: a batch
/// already recorded for the cycle is left as it is.
async fn record(conn: &mut PgConnection, batch: &BatchRecord, sub: &str) -> Result<(), String> {
    if record_batch(conn, batch)
        .await
        .map_err(|e| format!("cannot record the batch for {sub}: {e}"))?
    {
        record_items(conn, batch.id, batch.merchant, batch.cutoff)
            .await
            .map_err(|e| format!("cannot record the items for {sub}: {e}"))?;
    }
    Ok(())
}

/// A batch for one merchant's cycle, ready to record.
fn batch_for(
    merchant: &mezgeb_engine::Merchant,
    cycle: &str,
    cutoff: Timestamp,
    payable: i64,
    stl_account: AccountId,
    hold_entry: EntryId,
    now: Timestamp,
) -> BatchRecord {
    BatchRecord {
        id: Uuid::now_v7(),
        merchant: merchant.account,
        cycle: cycle.to_owned(),
        cutoff,
        payable,
        currency: merchant.currency,
        stl_account,
        hold_entry,
        created_at: now,
    }
}

pub async fn run(
    conn: &mut PgConnection,
    command: SettleCommand,
    now: Timestamp,
) -> Result<(String, bool), String> {
    let chart_text = std::fs::read_to_string(&command.chart)
        .map_err(|e| format!("cannot read the chart {}: {e}", command.chart.display()))?;
    let chart = Chart::from_toml(&chart_text).map_err(|e| format!("bad chart: {e}"))?;
    let registry = TemplateRegistry::standard();
    let cutoff = Timestamp::from_micros(cutoff_micros(&command.cycle, command.hold_back_days)?);
    let options = PostOptions::default();

    let merchants = merchants(conn)
        .await
        .map_err(|e| format!("cannot list the merchants: {e}"))?;

    let mut paid = 0u64;
    let mut skipped = 0u64;
    let mut out = String::new();
    for merchant in &merchants {
        let money = |minor: i64| Money::from_minor(minor, merchant.currency).to_decimal_string();
        let key = IdempotencyKey::new(format!(
            "settle-{}-{}",
            merchant.account.as_uuid(),
            command.cycle
        ))
        .map_err(|e| format!("cannot build the hold key: {e}"))?;
        let payable = payable_as_of(conn, merchant.account, cutoff)
            .await
            .map_err(|e| format!("cannot read what {} is owed: {e}", merchant.sub_account))?;

        // The hold's key is the gate: if it is already posted, this cycle is
        // done for the merchant — only make sure the batch is recorded.
        if let Some(existing) = entry_record_by_key(conn, merchant.client, &key)
            .await
            .map_err(|e| format!("cannot look up {}'s hold: {e}", merchant.sub_account))?
        {
            let (stl, amount) = hold_outcome(&existing)?;
            let batch = batch_for(
                merchant,
                &command.cycle,
                cutoff,
                amount,
                stl,
                existing.entry.id(),
                now,
            );
            record(conn, &batch, &merchant.sub_account).await?;
            out.push_str(&format!(
                "{}: already held {} ({})\n",
                merchant.sub_account,
                money(amount),
                existing.entry.id()
            ));
            skipped += 1;
            continue;
        }

        if payable <= command.minimum {
            out.push_str(&format!(
                "{}: nothing to pay (owed {})\n",
                merchant.sub_account,
                money(payable)
            ));
            skipped += 1;
            continue;
        }

        // Open a fresh 2040 pending-settlement account for this cycle (keyed, so
        // a rerun that reaches here before the hold posted reuses it).
        let open_key = IdempotencyKey::new(format!(
            "settle-open-{}-{}",
            merchant.account.as_uuid(),
            command.cycle
        ))
        .map_err(|e| format!("cannot build the open key: {e}"))?;
        let new_id = AccountId::from_uuid(Uuid::now_v7())
            .map_err(|e| format!("cannot mint an account id: {e}"))?;
        let reference = pending_reference(&merchant.sub_account, &command.cycle);
        let opened =
            open_account_keyed(conn, merchant.client, &open_key, new_id, &chart, &reference)
                .await
                .map_err(|e| format!("cannot open {reference}: {e}"))?;
        let stl = opened.account().id();

        // Draft the hold against a view of the two accounts, and post it owned
        // by the merchant's client.
        let mut view: BTreeMap<AccountId, Account> = BTreeMap::new();
        for id in [merchant.account, stl] {
            if let Some(account) = get_account(conn, id)
                .await
                .map_err(|e| format!("cannot read account {id}: {e}"))?
            {
                view.insert(id, account);
            }
        }
        let request = OperationRequest {
            template: HOLD_TEMPLATE.to_owned(),
            accounts: BTreeMap::from([
                (MERCHANT_ROLE.to_owned(), merchant.account),
                (PENDING_ROLE.to_owned(), stl),
            ]),
            amounts: BTreeMap::from([(
                AMOUNT.to_owned(),
                Money::from_minor(payable, merchant.currency),
            )]),
            metadata: BTreeMap::from([("settlement_cycle".to_owned(), command.cycle.clone())]),
            event_time: None,
            refunds: None,
        };
        let draft = registry
            .draft(&request, &view)
            .map_err(|e| format!("cannot draft {}'s hold: {e}", merchant.sub_account))?;
        let entry_id = EntryId::from_uuid(Uuid::now_v7())
            .map_err(|e| format!("cannot mint an entry id: {e}"))?;
        let posted = post_entry_with(
            conn,
            PostRequest::new(entry_id, merchant.client, key, draft),
            &options,
        )
        .await
        .map_err(|e| format!("cannot post {}'s hold: {e}", merchant.sub_account))?;

        let batch = batch_for(
            merchant,
            &command.cycle,
            cutoff,
            payable,
            stl,
            posted.id(),
            now,
        );
        record(conn, &batch, &merchant.sub_account).await?;
        out.push_str(&format!(
            "{}: held {} ({})\n",
            merchant.sub_account,
            money(payable),
            posted.id()
        ));
        paid += 1;
    }

    out.push_str(&format!(
        "cycle {}: {paid} paid, {skipped} skipped (cutoff held back {} day(s))\n",
        command.cycle, command.hold_back_days
    ));
    Ok((out, true))
}

pub const PAYOUT_USAGE: &str = "       mezgeb-cli payout --cycle YYYY-MM-DD --chart FILE \
                                [--bounced SUB]... [--database-url URL]";

/// A parsed `payout` command: close a cycle's held batches with the outcome a
/// bank statement reports — sent unless the merchant's payout bounced.
#[derive(Debug, PartialEq, Eq)]
pub struct PayoutCommand {
    /// The cycle whose held batches to close, `YYYY-MM-DD`.
    pub cycle: String,
    /// The chart the sent/failed postings resolve accounts from.
    pub chart: PathBuf,
    /// Merchant sub-accounts whose payout the bank bounced (funds returned).
    pub bounced: Vec<String>,
}

pub fn parse_payout(rest: &[String]) -> Result<PayoutCommand, String> {
    let mut cycle = None;
    let mut chart = None;
    let mut bounced = Vec::new();
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cycle" => cycle = Some(args.next().ok_or("--cycle needs a date")?.clone()),
            "--chart" => chart = Some(PathBuf::from(args.next().ok_or("--chart needs a file")?)),
            "--bounced" => bounced.push(args.next().ok_or("--bounced needs a merchant")?.clone()),
            other => return Err(format!("unknown argument {other:?}\n{PAYOUT_USAGE}")),
        }
    }
    let cycle = cycle.ok_or(format!("payout needs --cycle YYYY-MM-DD\n{PAYOUT_USAGE}"))?;
    let chart = chart.ok_or(format!("payout needs --chart FILE\n{PAYOUT_USAGE}"))?;
    Ok(PayoutCommand {
        cycle,
        chart,
        bounced,
    })
}

/// Posts a batch's outcome, idempotently, and returns the entry that did it.
/// `sent` moves the whole pending settlement to the bank; `failed` returns it
/// to the merchant. A rerun replays the same posting.
async fn post_outcome(
    conn: &mut PgConnection,
    registry: &TemplateRegistry,
    options: &PostOptions,
    batch: &HeldBatch,
    sent: bool,
    customer: AccountId,
) -> Result<EntryId, String> {
    let key = IdempotencyKey::new(format!(
        "payout-{}-{}",
        if sent { "sent" } else { "failed" },
        batch.id
    ))
    .map_err(|e| format!("cannot build the outcome key: {e}"))?;
    if let Some(existing) = entry_record_by_key(conn, batch.client, &key)
        .await
        .map_err(|e| format!("cannot look up {}'s outcome: {e}", batch.merchant_sub))?
    {
        return Ok(existing.entry.id());
    }
    // sent: Dr pending_settlement / Cr customer_funds; failed: Cr merchant_balance.
    let (template, other_role, other) = if sent {
        (SENT_TEMPLATE, CUSTOMER_ROLE, customer)
    } else {
        (FAILED_TEMPLATE, MERCHANT_ROLE, batch.merchant)
    };
    let mut view: BTreeMap<AccountId, Account> = BTreeMap::new();
    for id in [batch.stl_account, other] {
        if let Some(account) = get_account(conn, id)
            .await
            .map_err(|e| format!("cannot read account {id}: {e}"))?
        {
            view.insert(id, account);
        }
    }
    let request = OperationRequest {
        template: template.to_owned(),
        accounts: BTreeMap::from([
            (PENDING_ROLE.to_owned(), batch.stl_account),
            (other_role.to_owned(), other),
        ]),
        amounts: BTreeMap::from([(
            AMOUNT.to_owned(),
            Money::from_minor(batch.payable, batch.currency),
        )]),
        metadata: BTreeMap::new(),
        event_time: None,
        refunds: None,
    };
    let draft = registry
        .draft(&request, &view)
        .map_err(|e| format!("cannot draft {}'s outcome: {e}", batch.merchant_sub))?;
    let entry_id =
        EntryId::from_uuid(Uuid::now_v7()).map_err(|e| format!("cannot mint an entry id: {e}"))?;
    let posted = post_entry_with(
        conn,
        PostRequest::new(entry_id, batch.client, key, draft),
        options,
    )
    .await
    .map_err(|e| format!("cannot post {}'s outcome: {e}", batch.merchant_sub))?;
    Ok(posted.id())
}

pub async fn run_payout(
    conn: &mut PgConnection,
    command: PayoutCommand,
    now: Timestamp,
) -> Result<(String, bool), String> {
    let chart_text = std::fs::read_to_string(&command.chart)
        .map_err(|e| format!("cannot read the chart {}: {e}", command.chart.display()))?;
    let _ = Chart::from_toml(&chart_text).map_err(|e| format!("bad chart: {e}"))?;
    let registry = TemplateRegistry::standard();
    let options = PostOptions::default();
    let customer = customer_funds(conn)
        .await
        .map_err(|e| format!("cannot find the bank account: {e}"))?
        .ok_or("no 1010 customer-funds account to pay out of")?;
    let bounced: std::collections::BTreeSet<&str> =
        command.bounced.iter().map(String::as_str).collect();

    let held = held_batches_for(conn, &command.cycle)
        .await
        .map_err(|e| format!("cannot list the held batches: {e}"))?;

    let mut sent = 0u64;
    let mut failed = 0u64;
    let mut out = String::new();
    for batch in &held {
        let money = |minor: i64| Money::from_minor(minor, batch.currency).to_decimal_string();
        let is_sent = !bounced.contains(batch.merchant_sub.as_str());
        let outcome = post_outcome(conn, &registry, &options, batch, is_sent, customer).await?;
        let status = if is_sent { "sent" } else { "failed" };
        close_batch(conn, batch.id, status, outcome, now)
            .await
            .map_err(|e| format!("cannot close {}'s batch: {e}", batch.merchant_sub))?;
        out.push_str(&format!(
            "{}: {status} {} ({outcome})\n",
            batch.merchant_sub,
            money(batch.payable)
        ));
        if is_sent {
            sent += 1;
        } else {
            failed += 1;
        }
    }

    out.push_str(&format!(
        "cycle {}: {sent} sent, {failed} failed\n",
        command.cycle
    ));
    Ok((out, true))
}
