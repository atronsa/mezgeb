//! The offline / escrow exposure report (step 3.05): it reads the ledger's
//! escrow (2050) and loss (5030) balances and the offline operational records
//! as one snapshot, and reconciles the two. It reuses the offline test world,
//! so it exercises the real voucher, receipt, settlement, expiry and shortfall
//! paths — not a parallel model.

mod offline_support;
mod support;

use std::collections::BTreeMap;

use mezgeb_core::Currency;
use mezgeb_engine::offline_exposure;
use mezgeb_offline::Outcome;
use offline_support::*;
use support::TestResult;

/// Tier A: 7 days to expiry, then 7 of grace (as in the lifecycle test).
const RETURN_AT: i64 = NOW + 14 * DAY + HOUR;

fn etb_of(map: &BTreeMap<Currency, i64>) -> i64 {
    map.get(&Currency::ETB).copied().unwrap_or(0)
}

/// Escrow held tracks reservation, partial settlement and the return on
/// expiry; a duplicate upload changes nothing; and it always equals the
/// voucher's own escrow-account balance.
#[tokio::test]
async fn exposure_tracks_escrow_settlement_and_duplicates() -> TestResult {
    let Some(w) = world(10_000, 200).await? else {
        return Ok(());
    };
    let mut conn = w.db.app().await?;
    let escrow = w.voucher.voucher.escrow_account_id;

    // Just issued: the whole voucher is held in escrow, one live voucher.
    let e = offline_exposure(&mut conn).await?;
    assert_eq!(etb_of(&e.escrow_held), 10_000);
    assert_eq!(e.escrow_held.len(), 1);
    assert_eq!(e.live_vouchers, 1);
    assert_eq!(e.awaiting_sync.count, 0);
    assert!(e.unrecovered_losses.is_empty());
    assert_eq!(e.unpaid_shortfalls.count, 0);
    assert_eq!(e.open_disputes, 0);
    // Reconciles with the voucher's escrow account.
    assert_eq!(etb_of(&e.escrow_held), balance(&mut conn, escrow).await?);

    // Partial settlement: a 60 ETB receipt draws escrow down to 40 ETB.
    let chain = w.chain(&[(COFFEE, 6_000)])?;
    assert_eq!(
        w.upload(&mut conn, &chain[0]).await?.outcome,
        Outcome::Settled
    );
    let e = offline_exposure(&mut conn).await?;
    assert_eq!(etb_of(&e.escrow_held), 4_000);
    assert_eq!(e.live_vouchers, 1);
    assert_eq!(etb_of(&e.escrow_held), balance(&mut conn, escrow).await?);

    // Duplicate synchronisation: the same receipt again changes nothing.
    assert_eq!(
        w.upload(&mut conn, &chain[0]).await?.outcome,
        Outcome::Duplicate
    );
    assert_eq!(
        etb_of(&offline_exposure(&mut conn).await?.escrow_held),
        4_000
    );

    // Expiry and return: the 40 ETB left goes back, nothing stays at stake.
    w.tick(&mut conn, NOW + 7 * DAY).await?;
    w.tick(&mut conn, RETURN_AT).await?;
    let e = offline_exposure(&mut conn).await?;
    assert!(e.escrow_held.is_empty());
    assert_eq!(e.live_vouchers, 0);
    assert_eq!(balance(&mut conn, escrow).await?, 0);

    drop(conn);
    w.db.drop().await?;
    Ok(())
}

/// A receipt uploaded before its predecessor waits for the gap: it is
/// exposure awaiting synchronisation, and it does not draw escrow until it
/// settles, so the two measures never double-count.
#[tokio::test]
async fn exposure_awaiting_sync_does_not_touch_escrow_until_it_settles() -> TestResult {
    let Some(w) = world(10_000, 0).await? else {
        return Ok(());
    };
    let mut conn = w.db.app().await?;
    let chain = w.chain(&[(COFFEE, 2_000), (STALL, 3_000)])?;

    // Upload the second receipt first: it cannot settle, it waits.
    assert_eq!(
        w.upload(&mut conn, &chain[1]).await?.outcome,
        Outcome::WaitingForGap
    );
    let e = offline_exposure(&mut conn).await?;
    assert_eq!(e.awaiting_sync.count, 1);
    assert_eq!(etb_of(&e.awaiting_sync.amount), 3_000);
    // The waiting receipt is not posted, so escrow is still fully held.
    assert_eq!(etb_of(&e.escrow_held), 10_000);

    // Its predecessor arrives: both settle, nothing is left waiting, and
    // escrow has now been drawn down by both.
    w.upload(&mut conn, &chain[0]).await?;
    let e = offline_exposure(&mut conn).await?;
    assert_eq!(e.awaiting_sync.count, 0);
    assert_eq!(etb_of(&e.escrow_held), 5_000);

    drop(conn);
    w.db.drop().await?;
    Ok(())
}

/// A late receipt the wallet cannot cover is paid from the platform's money:
/// unrecovered losses (5030) equal the unpaid shortfall, to the santim (E29).
#[tokio::test]
async fn exposure_losses_reconcile_with_unpaid_shortfalls() -> TestResult {
    let Some(w) = world(10_000, 200).await? else {
        return Ok(());
    };
    let mut conn = w.db.app().await?;
    let chain = w.chain(&[(STALL, 9_000)])?;

    // The voucher expires and its escrow returns before the receipt arrives.
    w.tick(&mut conn, NOW + 7 * DAY).await?;
    w.tick(&mut conn, RETURN_AT).await?;
    // The wallet is spent down to 25 ETB, below the 90 ETB receipt.
    w.spend_wallet_to(2_500).await?;
    let late = w
        .upload_at(&mut conn, &chain[0], RETURN_AT + 6 * DAY)
        .await?;
    assert_eq!(late.outcome, Outcome::SettledLate);

    let e = offline_exposure(&mut conn).await?;
    // 65 ETB came from the loss account; the wallet paid 25 ETB.
    assert_eq!(etb_of(&e.unrecovered_losses), 6_500);
    assert_eq!(e.unpaid_shortfalls.count, 1);
    assert_eq!(etb_of(&e.unpaid_shortfalls.amount), 6_500);
    // The ledger's loss balance reconciles with the operational shortfalls.
    assert_eq!(e.unrecovered_losses, e.unpaid_shortfalls.amount);
    // Escrow returned already; nothing live, nothing waiting.
    assert!(e.escrow_held.is_empty());
    assert_eq!(e.live_vouchers, 0);
    assert_eq!(e.awaiting_sync.count, 0);

    drop(conn);
    w.db.drop().await?;
    Ok(())
}
