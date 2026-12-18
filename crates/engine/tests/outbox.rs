//! Transactional outbox and event stream (step 3.06, ADR-0026).
//!
//! Every posting writes exactly one event, in the same transaction and in
//! commit order. The cursor read streams them, filters by account while
//! keeping that order, and — the delivery guarantees — an event survives a
//! lost response after commit (at-least-once), while a posting that rolls back
//! before commit leaves no event (atomic with its entry).

mod support;

use mezgeb_core::Timestamp;
use mezgeb_core::{
    AccountId, Chart, ClientId, Currency, EntryDraft, EntryId, IdempotencyKey, Ledger, LedgerError,
    Money,
};
use mezgeb_engine::{
    FaultPoint, PgStore, PostOptions, PostRequest, events_after, post_entry_with, prune_outbox,
};
use support::{Server, TestResult, uuid7};

const CHART: &str = r#"
name = "Outbox chart"
currency = "ETB"

[[accounts]]
code = 1010
name = "Bank"
type = "asset"
kind = "system"
status = "active"

[[accounts]]
code = 2010
name = "Customer wallets"
type = "liability"
kind = "control"
prefix = "cust"
status = "active"
"#;

const BANK: u64 = 1;
const ABEBE: u64 = 2;
const HANA: u64 = 3;

fn etb(amount: i64) -> Money {
    Money::from_minor(amount, Currency::ETB)
}

fn account(n: u64) -> Result<AccountId, mezgeb_core::IdError> {
    uuid7(n).parse()
}

/// Opens the chart's accounts and returns the store to post through.
async fn setup(db: &support::TestDb) -> Result<(PgStore, ClientId), Box<dyn std::error::Error>> {
    let client: ClientId = uuid7(0xc11e).parse()?;
    let mut store = PgStore::new(db.app_pool().await?, client);
    let chart = Chart::from_toml(CHART)?;
    store.open_account(account(BANK)?, &chart, "1010").await?;
    store
        .open_account(account(ABEBE)?, &chart, "2010:cust-abebe")
        .await?;
    store
        .open_account(account(HANA)?, &chart, "2010:cust-hana")
        .await?;
    Ok((store, client))
}

#[tokio::test]
async fn each_posting_writes_one_event_in_commit_order() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let (mut store, _client) = setup(&db).await?;

    let mut posted = Vec::new();
    for amount in [100i64, 200, 300] {
        let id: EntryId = uuid7(1000 + amount as u64).parse()?;
        store
            .post(
                id,
                EntryDraft::default()
                    .debit(account(BANK)?, etb(amount))
                    .credit(account(ABEBE)?, etb(amount)),
            )
            .await?;
        posted.push(id);
    }

    let mut conn = db.app().await?;
    let page = events_after(&mut conn, None, None, 100).await?;
    assert_eq!(page.events.len(), 3, "one event per posting");
    assert_eq!(page.next, None, "a short page ends the stream");

    // Commit order: cursors and chain positions strictly increasing, entries in
    // the order they were posted, all of type "posted".
    let cursors: Vec<u64> = page.events.iter().map(|e| e.cursor).collect();
    assert!(cursors.windows(2).all(|w| w[0] < w[1]), "cursors increase");
    let positions: Vec<u64> = page.events.iter().map(|e| e.chain_position).collect();
    assert!(
        positions.windows(2).all(|w| w[0] < w[1]),
        "chain positions increase"
    );
    assert_eq!(
        page.events.iter().map(|e| e.entry).collect::<Vec<_>>(),
        posted,
        "events are in posting order"
    );
    for event in &page.events {
        assert_eq!(event.event_type, "posted");
        assert!(
            event.account_ids.contains(&account(BANK)?.as_uuid())
                && event.account_ids.contains(&account(ABEBE)?.as_uuid()),
            "both accounts are on the event"
        );
        assert!(
            event.payload.contains("standard") && event.payload.contains("sequence"),
            "payload carries the body: {}",
            event.payload
        );
    }

    db.drop().await?;
    Ok(())
}

#[tokio::test]
async fn events_paginate_by_cursor() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let (mut store, _client) = setup(&db).await?;
    for k in 0..5 {
        store
            .post(
                uuid7(2000 + k).parse()?,
                EntryDraft::default()
                    .debit(account(BANK)?, etb(10))
                    .credit(account(ABEBE)?, etb(10)),
            )
            .await?;
    }

    let mut conn = db.app().await?;
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = events_after(&mut conn, after, None, 2).await?;
        seen.extend(page.events.iter().map(|e| e.cursor));
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(seen.len(), 5, "every event is paged through exactly once");
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "no repeats, in order");

    db.drop().await?;
    Ok(())
}

#[tokio::test]
async fn per_account_filter_keeps_commit_order() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let (mut store, _client) = setup(&db).await?;

    // Two postings touch HANA, one does not; the filter returns only the two,
    // in commit order.
    store
        .post(
            uuid7(3001).parse()?,
            EntryDraft::default()
                .debit(account(BANK)?, etb(10))
                .credit(account(HANA)?, etb(10)),
        )
        .await?;
    store
        .post(
            uuid7(3002).parse()?,
            EntryDraft::default()
                .debit(account(BANK)?, etb(20))
                .credit(account(ABEBE)?, etb(20)),
        )
        .await?;
    store
        .post(
            uuid7(3003).parse()?,
            EntryDraft::default()
                .debit(account(HANA)?, etb(5))
                .credit(account(BANK)?, etb(5)),
        )
        .await?;

    let mut conn = db.app().await?;
    let page = events_after(&mut conn, None, Some(account(HANA)?.as_uuid()), 100).await?;
    assert_eq!(page.events.len(), 2, "only HANA's events");
    assert_eq!(
        page.events.iter().map(|e| e.entry).collect::<Vec<_>>(),
        vec![uuid7(3001).parse::<EntryId>()?, uuid7(3003).parse()?],
        "in commit order"
    );

    db.drop().await?;
    Ok(())
}

#[tokio::test]
async fn an_event_survives_a_lost_response_after_commit() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let (_store, client) = setup(&db).await?;

    // Post with a fault right after COMMIT: the entry and its event committed,
    // but the caller sees an error (a lost response ≈ a crash before delivery).
    let id: EntryId = uuid7(4001).parse()?;
    let pool = db.app_pool().await?;
    let mut conn = pool.acquire().await?;
    let request = PostRequest::new(
        id,
        client,
        IdempotencyKey::new("after-commit")?,
        EntryDraft::default()
            .debit(account(BANK)?, etb(50))
            .credit(account(ABEBE)?, etb(50)),
    );
    let options = PostOptions {
        fault: Some(FaultPoint::AfterCommit),
        ..PostOptions::default()
    };
    match post_entry_with(&mut conn, request, &options).await {
        Err(LedgerError::Storage(m)) if m.starts_with("test hook") => {}
        other => return Err(format!("expected a lost response, got {other:?}").into()),
    }

    // The event is durable and delivered on the next pull, by its entry id.
    let mut read = db.app().await?;
    let page = events_after(&mut read, None, None, 100).await?;
    assert_eq!(page.events.len(), 1, "the event survived the lost response");
    assert_eq!(page.events[0].entry, id);

    db.drop().await?;
    Ok(())
}

#[tokio::test]
async fn a_rolled_back_posting_leaves_no_event() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let (_store, client) = setup(&db).await?;

    // Post with a fault just before COMMIT: the whole transaction rolls back,
    // so neither the entry nor its event is written.
    let pool = db.app_pool().await?;
    let mut conn = pool.acquire().await?;
    let request = PostRequest::new(
        uuid7(5001).parse()?,
        client,
        IdempotencyKey::new("before-commit")?,
        EntryDraft::default()
            .debit(account(BANK)?, etb(70))
            .credit(account(ABEBE)?, etb(70)),
    );
    let options = PostOptions {
        fault: Some(FaultPoint::BeforeCommit),
        ..PostOptions::default()
    };
    match post_entry_with(&mut conn, request, &options).await {
        Err(LedgerError::Storage(m)) if m.starts_with("test hook") => {}
        other => return Err(format!("expected a crash, got {other:?}").into()),
    }

    let mut read = db.app().await?;
    let page = events_after(&mut read, None, None, 100).await?;
    assert!(
        page.events.is_empty(),
        "a rolled-back posting leaves no event"
    );

    db.drop().await?;
    Ok(())
}

#[tokio::test]
async fn retention_prunes_old_events_past_the_horizon() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let (mut store, _client) = setup(&db).await?;
    for k in 0..3 {
        store
            .post(
                uuid7(6000 + k).parse()?,
                EntryDraft::default()
                    .debit(account(BANK)?, etb(10))
                    .credit(account(ABEBE)?, etb(10)),
            )
            .await?;
    }

    // Pruning runs as the owner (the service role cannot delete). A cutoff
    // before any event keeps them all; one after every event removes them.
    let mut owner = db.owner().await?;
    assert_eq!(
        prune_outbox(&mut owner, Timestamp::from_micros(0)).await?,
        0,
        "nothing older than the epoch"
    );
    // 2100-01-01, comfortably after the just-posted events.
    let far_future = Timestamp::from_micros(4_102_444_800_000_000);
    assert_eq!(
        prune_outbox(&mut owner, far_future).await?,
        3,
        "every event is older than the far future"
    );
    let page = events_after(&mut owner, None, None, 100).await?;
    assert!(page.events.is_empty(), "the stream is empty after pruning");

    db.drop().await?;
    Ok(())
}
