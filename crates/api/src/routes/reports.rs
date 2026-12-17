//! Reports: trial balance, balance sheet, income statement and ageing.

use std::collections::BTreeMap;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use mezgeb_core::{Currency, Money, Timestamp};
use mezgeb_engine::{AsOf, BalanceSheetLine, FeeWindow, IncomeStatementLine};
use mezgeb_ops::AGED_ACCOUNTS;
use serde::Deserialize;
use serde_json::{Value, json};

use super::common::{ApiResult, connection};
use crate::AppState;
use crate::auth::scope::{Auth, ReportsRead};
use crate::http::extract::QueryParams;
use crate::http::reply::json_response;
use crate::problem::ApiError;
use crate::wire::{MoneyJson, format_time, now, parse_time};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/reports/trial-balance", get(trial_balance))
        .route("/v1/reports/balance-sheet", get(balance_sheet))
        .route("/v1/reports/income-statement", get(income_statement))
        .route("/v1/reports/fee-revenue", get(fee_revenue))
        .route("/v1/reports/offline-exposure", get(offline_exposure))
        .route("/v1/reports/ageing", get(ageing))
}

/// Per-currency totals as a list of money amounts, each naming its currency.
fn totals_json(totals: &BTreeMap<Currency, i64>) -> Vec<Value> {
    totals
        .iter()
        .map(|(currency, amount)| json!(MoneyJson::from(Money::from_minor(*amount, *currency))))
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialBalanceQuery {
    period_id: Option<i64>,
    as_of: Option<String>,
}

async fn trial_balance(
    State(state): State<AppState>,
    Auth(_caller, _): Auth<ReportsRead>,
    QueryParams(query): QueryParams<TrialBalanceQuery>,
) -> ApiResult {
    let as_of = match (query.period_id, &query.as_of) {
        (Some(_), Some(_)) => {
            return Err(ApiError::invalid(
                "/query",
                "give period_id or as_of, not both",
            ));
        }
        (Some(period), None) => AsOf::Period(period),
        (None, Some(text)) => AsOf::Time(parse_time(text, "/query/as_of")?),
        (None, None) => AsOf::Now,
    };
    let mut conn = connection(&state).await?;
    let tb = mezgeb_engine::trial_balance(&mut conn, as_of).await?;
    let rows: Vec<Value> = tb
        .rows
        .iter()
        .map(|r| {
            let money = |minor: i64| MoneyJson::from(Money::from_minor(minor, r.currency));
            json!({
                "account": r.account.to_string(),
                "reference": r.reference,
                "type": r.account_type.as_str(),
                "debits_total": money(r.debits_total),
                "credits_total": money(r.credits_total),
                "debit_balance": money(r.debit_balance()),
                "credit_balance": money(r.credit_balance()),
            })
        })
        .collect();
    let totals: Vec<Value> = tb
        .totals()
        .iter()
        .map(|(currency, (debits, credits))| {
            json!({
                "debit_balances": MoneyJson::from(Money::from_minor(*debits, *currency)),
                "credit_balances": MoneyJson::from(Money::from_minor(*credits, *currency)),
            })
        })
        .collect();
    let (period_id, time) = match as_of {
        AsOf::Period(p) => (Some(p), None),
        AsOf::Time(t) => (None, Some(format_time(t))),
        AsOf::Now => (None, None),
    };
    Ok(json_response(
        StatusCode::OK,
        json!({
            "as_of": {"period_id": period_id, "time": time},
            "rows": rows,
            "totals": totals,
            "balanced": tb.is_balanced(),
        }),
    ))
}

/// `{period_id, time}` describing which moment a report was computed at.
fn as_of_json(as_of: AsOf) -> Value {
    match as_of {
        AsOf::Period(p) => json!({"period_id": p, "time": Value::Null}),
        AsOf::Time(t) => json!({"period_id": Value::Null, "time": format_time(t)}),
        AsOf::Now => json!({"period_id": Value::Null, "time": Value::Null}),
    }
}

/// One classified statement line.
fn statement_line(account: String, reference: &str, account_type: &str, amount: Money) -> Value {
    json!({
        "account": account,
        "reference": reference,
        "type": account_type,
        "amount": MoneyJson::from(amount),
    })
}

fn balance_sheet_line(line: &BalanceSheetLine) -> Value {
    statement_line(
        line.account.to_string(),
        &line.reference,
        line.account_type.as_str(),
        Money::from_minor(line.amount, line.currency),
    )
}

fn income_statement_line(line: &IncomeStatementLine) -> Value {
    statement_line(
        line.account.to_string(),
        &line.reference,
        line.account_type.as_str(),
        Money::from_minor(line.amount, line.currency),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BalanceSheetQuery {
    period_id: Option<i64>,
    as_of: Option<String>,
}

async fn balance_sheet(
    State(state): State<AppState>,
    Auth(_caller, _): Auth<ReportsRead>,
    QueryParams(query): QueryParams<BalanceSheetQuery>,
) -> ApiResult {
    let as_of = match (query.period_id, &query.as_of) {
        (Some(_), Some(_)) => {
            return Err(ApiError::invalid(
                "/query",
                "give period_id or as_of, not both",
            ));
        }
        (Some(period), None) => AsOf::Period(period),
        (None, Some(text)) => AsOf::Time(parse_time(text, "/query/as_of")?),
        (None, None) => AsOf::Now,
    };
    let mut conn = connection(&state).await?;
    let bs = mezgeb_engine::balance_sheet(&mut conn, as_of).await?;
    Ok(json_response(
        StatusCode::OK,
        json!({
            "as_of": as_of_json(as_of),
            "assets": bs.assets.iter().map(balance_sheet_line).collect::<Vec<_>>(),
            "liabilities": bs.liabilities.iter().map(balance_sheet_line).collect::<Vec<_>>(),
            "equity": bs.equity.iter().map(balance_sheet_line).collect::<Vec<_>>(),
            "net_income": totals_json(&bs.net_income),
            "totals": {
                "assets": totals_json(&bs.assets_total()),
                "liabilities": totals_json(&bs.liabilities_total()),
                "equity": totals_json(&bs.equity_total()),
            },
            "balanced": bs.is_balanced(),
        }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IncomeStatementQuery {
    from_period_id: Option<i64>,
    to_period_id: Option<i64>,
    from: Option<String>,
    to: Option<String>,
}

async fn income_statement(
    State(state): State<AppState>,
    Auth(_caller, _): Auth<ReportsRead>,
    QueryParams(query): QueryParams<IncomeStatementQuery>,
) -> ApiResult {
    let to = match (query.to_period_id, &query.to) {
        (Some(_), Some(_)) => {
            return Err(ApiError::invalid(
                "/query",
                "give to_period_id or to, not both",
            ));
        }
        (Some(period), None) => AsOf::Period(period),
        (None, Some(text)) => AsOf::Time(parse_time(text, "/query/to")?),
        (None, None) => AsOf::Now,
    };
    // The window opens at inception unless a start is given.
    let from = match (query.from_period_id, &query.from) {
        (Some(_), Some(_)) => {
            return Err(ApiError::invalid(
                "/query",
                "give from_period_id or from, not both",
            ));
        }
        (Some(period), None) => AsOf::Period(period),
        (None, Some(text)) => AsOf::Time(parse_time(text, "/query/from")?),
        (None, None) => AsOf::Time(Timestamp::from_micros(0)),
    };
    let mut conn = connection(&state).await?;
    let is = mezgeb_engine::income_statement(&mut conn, from, to).await?;
    Ok(json_response(
        StatusCode::OK,
        json!({
            "from": as_of_json(from),
            "to": as_of_json(to),
            "revenue": is.revenue.iter().map(income_statement_line).collect::<Vec<_>>(),
            "expenses": is.expenses.iter().map(income_statement_line).collect::<Vec<_>>(),
            "totals": {
                "revenue": totals_json(&is.revenue_total()),
                "expenses": totals_json(&is.expense_total()),
                "net_income": totals_json(&is.net_income()),
            },
        }),
    ))
}

/// `{period_id, from, to}` describing which fees a report covers.
fn fee_window_json(window: FeeWindow) -> Value {
    match window {
        FeeWindow::AllTime => {
            json!({"period_id": Value::Null, "from": Value::Null, "to": Value::Null})
        }
        FeeWindow::Period(p) => json!({"period_id": p, "from": Value::Null, "to": Value::Null}),
        FeeWindow::Between { from, to } => json!({
            "period_id": Value::Null,
            "from": format_time(from),
            "to": format_time(to),
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeeRevenueQuery {
    period_id: Option<i64>,
    from: Option<String>,
    to: Option<String>,
}

async fn fee_revenue(
    State(state): State<AppState>,
    Auth(_caller, _): Auth<ReportsRead>,
    QueryParams(query): QueryParams<FeeRevenueQuery>,
) -> ApiResult {
    let window = match (query.period_id, &query.from, &query.to) {
        (Some(period), None, None) => FeeWindow::Period(period),
        (Some(_), _, _) => {
            return Err(ApiError::invalid(
                "/query",
                "give period_id, or from/to, not both",
            ));
        }
        (None, None, None) => FeeWindow::AllTime,
        (None, from, to) => FeeWindow::Between {
            from: from
                .as_ref()
                .map(|t| parse_time(t, "/query/from"))
                .transpose()?
                .unwrap_or(Timestamp::from_micros(0)),
            to: to
                .as_ref()
                .map(|t| parse_time(t, "/query/to"))
                .transpose()?
                .unwrap_or_else(now),
        },
    };
    let mut conn = connection(&state).await?;
    let report = mezgeb_engine::fee_revenue(&mut conn, window).await?;
    let rows: Vec<Value> = report
        .rows
        .iter()
        .map(|r| {
            json!({
                "account": r.account.to_string(),
                "reference": r.reference,
                "channel": r.channel.clone(),
                "net": MoneyJson::from(Money::from_minor(r.net, r.currency)),
            })
        })
        .collect();
    let by_channel: Vec<Value> = report
        .by_channel()
        .iter()
        .map(|(channel, amounts)| {
            json!({
                "channel": channel.clone(),
                "amounts": totals_json(amounts),
            })
        })
        .collect();
    Ok(json_response(
        StatusCode::OK,
        json!({
            "window": fee_window_json(window),
            "rows": rows,
            "by_channel": by_channel,
            "totals": totals_json(&report.total()),
        }),
    ))
}

/// `{count, amount}` for a set of pending items.
fn pending_json(pending: &mezgeb_engine::Pending) -> Value {
    json!({
        "count": pending.count,
        "amount": totals_json(&pending.amount),
    })
}

async fn offline_exposure(
    State(state): State<AppState>,
    Auth(_caller, _): Auth<ReportsRead>,
) -> ApiResult {
    let mut conn = connection(&state).await?;
    let exposure = mezgeb_engine::offline_exposure(&mut conn).await?;
    Ok(json_response(
        StatusCode::OK,
        json!({
            "as_of": format_time(exposure.as_of),
            "escrow_held": totals_json(&exposure.escrow_held),
            "live_vouchers": exposure.live_vouchers,
            "awaiting_sync": pending_json(&exposure.awaiting_sync),
            "unrecovered_losses": totals_json(&exposure.unrecovered_losses),
            "unpaid_shortfalls": pending_json(&exposure.unpaid_shortfalls),
            "open_disputes": exposure.open_disputes,
        }),
    ))
}

async fn ageing(
    State(state): State<AppState>,
    Auth(_caller, _): Auth<ReportsRead>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> ApiResult {
    let mut codes = Vec::new();
    for pair in raw.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key != "code" {
            return Err(ApiError::invalid(
                "/query",
                format!("unknown parameter {key:?}"),
            ));
        }
        let code: u16 = value
            .parse()
            .ok()
            .filter(|c| (1000..=9999).contains(c))
            .ok_or_else(|| {
                ApiError::invalid("/query/code", format!("{value:?} is not an account code"))
            })?;
        codes.push(code);
    }
    if codes.len() > 20 {
        return Err(ApiError::invalid("/query/code", "at most 20 codes"));
    }
    if codes.is_empty() {
        codes = AGED_ACCOUNTS.to_vec();
    }
    let mut conn = connection(&state).await?;
    let items = mezgeb_engine::ageing(&mut conn, &codes, now()).await?;
    let body: Vec<Value> = items
        .iter()
        .map(|i| {
            json!({
                "account": i.account.id().to_string(),
                "reference": i.account.reference(),
                "balance": MoneyJson::from(i.account.balance()),
                "since": format_time(i.since),
                "age_seconds": i.age_micros / 1_000_000,
            })
        })
        .collect();
    Ok(json_response(StatusCode::OK, body))
}
