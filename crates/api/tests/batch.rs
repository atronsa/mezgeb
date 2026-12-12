//! Group-commit coordinator (ADR-0022, step 3.03): the batched API posting path
//! commits many concurrent posts correctly. Every one succeeds exactly once, no
//! entry id repeats, idempotent replay still returns the one entry, and the hash
//! chain stays clean — the same guarantees as the solo path, now through one
//! committer forming batches.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use common::{Api, BoxError, CLIENT, Contract, OPERATOR, TestServer, etb};
use mezgeb_api::batch::BatchPolicy;
use serde_json::json;

/// Opens an account and returns its id.
async fn open(api: &Api, token: &str, reference: &str) -> Result<String, BoxError> {
    let reply = api
        .post(
            "/v1/accounts",
            token,
            &format!("open-{reference}"),
            json!({ "reference": reference }),
        )
        .await?;
    assert_eq!(reply.status, 201, "{}", reply.body);
    Ok(reply.str("/id"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_batched_path_commits_concurrent_posts_and_keeps_the_chain_clean()
-> Result<(), BoxError> {
    let Some(server) = TestServer::start_batched(
        Duration::from_secs(30),
        BatchPolicy {
            committers: 3,
            max: 8,
            window: Duration::from_millis(5),
        },
    )
    .await
    .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    let contract = Arc::new(Contract::load().map_err(|e| e.to_string())?);
    let api = Api::new(&server.base, contract.clone());

    // Fund a set of wallets from the funding account.
    let wallets = 12usize;
    open(&api, OPERATOR, "1010").await?;
    for n in 0..wallets {
        open(&api, CLIENT, &format!("2010:cust-{n:03}")).await?;
    }
    for n in 0..wallets {
        let reply = api
            .post(
                "/v1/operations/deposit_confirmed.v1",
                CLIENT,
                &format!("dep-{n}"),
                json!({
                    "accounts": {
                        "customer_funds": "1010",
                        "customer_wallet": format!("2010:cust-{n:03}")
                    },
                    "amounts": {"amount": etb("1000.00")}
                }),
            )
            .await?;
        assert_eq!(reply.status, 201, "{}", reply.body);
    }

    // Post many transfers at once: the coordinator batches whatever is in flight
    // together. Each key is unique, so none is an idempotent replay, and the
    // small amounts never overdraw a wallet.
    let posts = 80usize;
    let mut handles = Vec::with_capacity(posts);
    for i in 0..posts {
        let api = api.clone();
        let payer = i % wallets;
        let payee = (i + 1) % wallets;
        handles.push(tokio::spawn(async move {
            api.post(
                "/v1/operations/p2p_transfer.v1",
                CLIENT,
                &format!("bp2p-{i}"),
                json!({
                    "accounts": {
                        "payer_wallet": format!("2010:cust-{payer:03}"),
                        "payee_wallet": format!("2010:cust-{payee:03}")
                    },
                    "amounts": {"amount": etb("1.00")}
                }),
            )
            .await
        }));
    }
    let mut ids = BTreeSet::new();
    for handle in handles {
        let reply = handle.await??;
        assert_eq!(reply.status, 201, "{}", reply.body);
        assert!(
            ids.insert(reply.str("/id")),
            "an entry id was committed twice"
        );
    }
    assert_eq!(ids.len(), posts, "every post committed exactly one entry");

    // Every entry chained and balanced cleanly across the batches.
    let mut verifier = server.db.verifier().await?;
    let report = mezgeb_engine::integrity_report(&mut verifier).await?;
    assert!(report.is_clean(), "chain not clean: {report:?}");
    drop(verifier);

    // A replay of one key, through the batched path, still returns its one entry.
    let replay = api
        .post(
            "/v1/operations/p2p_transfer.v1",
            CLIENT,
            "bp2p-0",
            json!({
                "accounts": {"payer_wallet": "2010:cust-000", "payee_wallet": "2010:cust-001"},
                "amounts": {"amount": etb("1.00")}
            }),
        )
        .await?;
    assert_eq!(replay.status, 200, "{}", replay.body);
    assert!(replay.replayed());

    // `finish` drops the database, which runs the ledger's full verification.
    server.finish().await.map_err(|e| e.to_string())?;
    Ok(())
}
