//! Reports: the trial balance, balance sheet and income statement at a
//! period's end, now and at a time; ageing.

use crate::common::{Api, BoxError, OPERATOR};

pub async fn trial_balance_and_ageing(api: &Api, period: i64) -> Result<(), BoxError> {
    let at_close = expect!(
        api.get(
            &format!("/v1/reports/trial-balance?period_id={period}"),
            OPERATOR
        )
        .await?,
        200
    );
    assert_eq!(at_close.body["balanced"], true);
    let now = expect!(api.get("/v1/reports/trial-balance", OPERATOR).await?, 200);
    assert_eq!(now.body["rows"], at_close.body["rows"]);
    expect!(
        api.get(
            "/v1/reports/trial-balance?as_of=2100-01-01T00:00:00Z",
            OPERATOR
        )
        .await?,
        200
    );

    // Balance sheet: balances at a closed period and now.
    let sheet = expect!(
        api.get(
            &format!("/v1/reports/balance-sheet?period_id={period}"),
            OPERATOR
        )
        .await?,
        200
    );
    assert_eq!(sheet.body["balanced"], true);
    let sheet_now = expect!(api.get("/v1/reports/balance-sheet", OPERATOR).await?, 200);
    assert_eq!(sheet_now.body["balanced"], true);

    // Income statement: inception to now, and up to a closed period. The
    // inception-to-period result equals that period's balance sheet net income.
    expect!(
        api.get("/v1/reports/income-statement", OPERATOR).await?,
        200
    );
    let to_close = expect!(
        api.get(
            &format!("/v1/reports/income-statement?to_period_id={period}"),
            OPERATOR
        )
        .await?,
        200
    );
    assert_eq!(
        to_close.body["totals"]["net_income"],
        sheet.body["net_income"]
    );

    // Fee revenue by channel: over all time, and restricted to a period.
    let fees = expect!(api.get("/v1/reports/fee-revenue", OPERATOR).await?, 200);
    assert!(fees.body["by_channel"].is_array());
    assert!(fees.body["totals"].is_array());
    expect!(
        api.get(
            &format!("/v1/reports/fee-revenue?period_id={period}"),
            OPERATOR
        )
        .await?,
        200
    );

    // Offline exposure: a consistent snapshot of escrow, awaiting-sync and
    // losses. (The offline scenarios run after this; the shape is checked here.)
    let exposure = expect!(
        api.get("/v1/reports/offline-exposure", OPERATOR).await?,
        200
    );
    assert!(exposure.body["escrow_held"].is_array());
    assert!(exposure.body["awaiting_sync"]["count"].is_number());
    assert!(exposure.body["unpaid_shortfalls"]["amount"].is_array());

    expect!(api.get("/v1/reports/ageing", OPERATOR).await?, 200);
    expect!(
        api.get("/v1/reports/ageing?code=2060&code=9030", OPERATOR)
            .await?,
        200
    );
    Ok(())
}
