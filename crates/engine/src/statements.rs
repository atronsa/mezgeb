//! Financial statements (step 3.05): the balance sheet and the income
//! statement.
//!
//! Both are thin classifications of the [`trial_balance`](crate::trial_balance),
//! so they reconcile to it — and therefore to the journal — to the santim by
//! construction (ADR-0025):
//!
//! - [`balance_sheet`] classifies one trial balance by account type: assets on
//!   one side, liabilities and equity on the other, with the accumulated
//!   revenue-minus-expense result folded into equity. It balances for the same
//!   reason the trial balance does (INV-2): the debit balances (assets and
//!   expenses) equal the credit balances (liabilities, equity and revenue), so
//!   `assets = liabilities + equity + (revenue − expenses)`.
//! - [`income_statement`] is the difference of two trial balances over a
//!   window, kept to the revenue and expense accounts. Because snapshots and
//!   stored totals are cumulative (ADR-0012, ADR-0016), a window's flow for a
//!   nominal account is `totals(to) − totals(from)` — no scan of the window's
//!   lines.

use std::collections::{BTreeMap, BTreeSet};

use mezgeb_core::{AccountId, AccountType, Currency, LedgerError, Side};
use sqlx::PgConnection;

use crate::reports::{AsOf, TrialBalanceRow, trial_balance};

/// One account's balance on a balance sheet, on its normal side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceSheetLine {
    pub account: AccountId,
    /// As written in the chart: `1010` or `2010:cust-abebe`.
    pub reference: String,
    pub account_type: AccountType,
    pub currency: Currency,
    /// The balance on the account's normal side (always ≥ 0 for a normal
    /// balance; a contra balance is negative).
    pub amount: i64,
}

/// A balance sheet as of one moment: assets against liabilities and equity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceSheet {
    pub as_of: AsOf,
    pub assets: Vec<BalanceSheetLine>,
    pub liabilities: Vec<BalanceSheetLine>,
    pub equity: Vec<BalanceSheetLine>,
    /// Accumulated revenue minus expenses up to `as_of`, per currency. This
    /// ledger posts no period-closing entries, so the nominal accounts carry
    /// their lifetime totals; their net is the current result, which belongs to
    /// equity. Folding it in is what makes the sheet balance.
    pub net_income: BTreeMap<Currency, i64>,
}

fn sum_by_currency(lines: &[BalanceSheetLine]) -> BTreeMap<Currency, i64> {
    let mut totals: BTreeMap<Currency, i64> = BTreeMap::new();
    for line in lines {
        *totals.entry(line.currency).or_insert(0) += line.amount;
    }
    totals
}

impl BalanceSheet {
    /// Total assets per currency.
    pub fn assets_total(&self) -> BTreeMap<Currency, i64> {
        sum_by_currency(&self.assets)
    }

    /// Total liabilities per currency.
    pub fn liabilities_total(&self) -> BTreeMap<Currency, i64> {
        sum_by_currency(&self.liabilities)
    }

    /// Total equity per currency, with the current result folded in.
    pub fn equity_total(&self) -> BTreeMap<Currency, i64> {
        let mut totals = sum_by_currency(&self.equity);
        for (currency, amount) in &self.net_income {
            *totals.entry(*currency).or_insert(0) += *amount;
        }
        totals
    }

    /// Whether assets equal liabilities plus equity in every currency. Always
    /// true for a correct ledger, because the trial balance balances (INV-2).
    pub fn is_balanced(&self) -> bool {
        let assets = self.assets_total();
        let mut other = self.liabilities_total();
        for (currency, amount) in self.equity_total() {
            *other.entry(currency).or_insert(0) += amount;
        }
        let mut currencies: BTreeSet<Currency> = assets.keys().copied().collect();
        currencies.extend(other.keys().copied());
        currencies
            .into_iter()
            .all(|c| assets.get(&c).copied().unwrap_or(0) == other.get(&c).copied().unwrap_or(0))
    }
}

/// The balance sheet as of `as_of`.
pub async fn balance_sheet(
    conn: &mut PgConnection,
    as_of: AsOf,
) -> Result<BalanceSheet, LedgerError> {
    let tb = trial_balance(conn, as_of).await?;
    let mut assets = Vec::new();
    let mut liabilities = Vec::new();
    let mut equity = Vec::new();
    let mut net_income: BTreeMap<Currency, i64> = BTreeMap::new();
    for row in &tb.rows {
        match row.account_type {
            AccountType::Asset => assets.push(line(row)),
            AccountType::Liability => liabilities.push(line(row)),
            AccountType::Equity => equity.push(line(row)),
            // Nominal accounts: their net result belongs to equity.
            AccountType::Revenue => *net_income.entry(row.currency).or_insert(0) += row.balance(),
            AccountType::Expense => *net_income.entry(row.currency).or_insert(0) -= row.balance(),
        }
    }
    net_income.retain(|_, amount| *amount != 0);
    Ok(BalanceSheet {
        as_of,
        assets,
        liabilities,
        equity,
        net_income,
    })
}

fn line(row: &TrialBalanceRow) -> BalanceSheetLine {
    BalanceSheetLine {
        account: row.account,
        reference: row.reference.clone(),
        account_type: row.account_type,
        currency: row.currency,
        amount: row.balance(),
    }
}

/// One nominal account's flow over the window, on its normal side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomeStatementLine {
    pub account: AccountId,
    /// As written in the chart: `4010` or `5010:fee-card`.
    pub reference: String,
    /// `Revenue` or `Expense`.
    pub account_type: AccountType,
    pub currency: Currency,
    /// The flow over the window on the account's normal side: revenue credited,
    /// expense debited. Positive for an ordinary flow.
    pub amount: i64,
}

/// An income statement over a window `(from, to]`: revenue and expense flows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomeStatement {
    /// The start of the window (its cumulative totals are subtracted).
    pub from: AsOf,
    /// The end of the window.
    pub to: AsOf,
    pub revenue: Vec<IncomeStatementLine>,
    pub expenses: Vec<IncomeStatementLine>,
}

impl IncomeStatement {
    /// Total revenue per currency.
    pub fn revenue_total(&self) -> BTreeMap<Currency, i64> {
        income_sum(&self.revenue)
    }

    /// Total expenses per currency.
    pub fn expense_total(&self) -> BTreeMap<Currency, i64> {
        income_sum(&self.expenses)
    }

    /// Revenue minus expenses per currency: the result for the window.
    pub fn net_income(&self) -> BTreeMap<Currency, i64> {
        let mut net = self.revenue_total();
        for (currency, amount) in self.expense_total() {
            *net.entry(currency).or_insert(0) -= amount;
        }
        net.retain(|_, amount| *amount != 0);
        net
    }
}

fn income_sum(lines: &[IncomeStatementLine]) -> BTreeMap<Currency, i64> {
    let mut totals: BTreeMap<Currency, i64> = BTreeMap::new();
    for line in lines {
        *totals.entry(line.currency).or_insert(0) += line.amount;
    }
    totals
}

/// The cumulative debit and credit totals, and the type and reference, of each
/// revenue or expense account in a trial balance, keyed by account.
type NominalTotals = BTreeMap<AccountId, (AccountType, String, Currency, i64, i64)>;

fn nominal_totals(rows: &[TrialBalanceRow]) -> NominalTotals {
    rows.iter()
        .filter(|r| matches!(r.account_type, AccountType::Revenue | AccountType::Expense))
        .map(|r| {
            (
                r.account,
                (
                    r.account_type,
                    r.reference.clone(),
                    r.currency,
                    r.debits_total,
                    r.credits_total,
                ),
            )
        })
        .collect()
}

/// The income statement over the window from `from` (exclusive) to `to`
/// (inclusive): the revenue and expense flows, computed as the difference of
/// each nominal account's cumulative totals at the two anchors.
///
/// `from` is typically the previous period's close (or inception); `to` is the
/// period's close or now. The caller is responsible for ordering the two; a
/// `from` after `to` yields negative flows.
pub async fn income_statement(
    conn: &mut PgConnection,
    from: AsOf,
    to: AsOf,
) -> Result<IncomeStatement, LedgerError> {
    let end = trial_balance(conn, to).await?;
    let start = trial_balance(conn, from).await?;
    let end_totals = nominal_totals(&end.rows);
    let start_totals = nominal_totals(&start.rows);

    let mut revenue = Vec::new();
    let mut expenses = Vec::new();
    // `end` is in chart order, and totals only grow (append-only), so every
    // account with a flow appears in `end`. Iterate it to keep chart order.
    for (account, (account_type, reference, currency, debits, credits)) in &end_totals {
        let (from_debits, from_credits) = start_totals
            .get(account)
            .map_or((0, 0), |(_, _, _, d, c)| (*d, *c));
        let debit_flow = debits - from_debits;
        let credit_flow = credits - from_credits;
        let amount = match account_type.normal_side() {
            Side::Credit => credit_flow - debit_flow,
            Side::Debit => debit_flow - credit_flow,
        };
        if debit_flow == 0 && credit_flow == 0 {
            continue;
        }
        let item = IncomeStatementLine {
            account: *account,
            reference: reference.clone(),
            account_type: *account_type,
            currency: *currency,
            amount,
        };
        match account_type {
            AccountType::Revenue => revenue.push(item),
            AccountType::Expense => expenses.push(item),
            _ => unreachable!("nominal_totals keeps only revenue and expense"),
        }
    }
    Ok(IncomeStatement {
        from,
        to,
        revenue,
        expenses,
    })
}
