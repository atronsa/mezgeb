//! Key revocation (step 3.12, ADR-0034): a revoked offline issuer key drops
//! out of the published trust list, so its vouchers and certificates are no
//! longer honoured; a revoked signing key stays listed (so signatures it made
//! before revocation still verify) but is flagged so the operator's
//! `close-period` refuses to sign a new checkpoint with it. Rotation keeps an
//! old, un-revoked key trusted alongside the new one.
//!
//! Revocation is an UPDATE, which only the owner role holds on these tables, so
//! these tests register and revoke over the owner connection.

mod support;

use mezgeb_engine::{
    IssuerKey, Signer, issuer_key_revoked, issuer_keys, revoke_issuer_key, revoke_signing_key,
    signing_key_revoked, signing_keys,
};
use mezgeb_offline::SecretKey;
use sha2::{Digest, Sha256};
use support::{Server, TestResult};

fn issuer(label: &str) -> IssuerKey {
    IssuerKey::from_secret(
        SecretKey::from_bytes(&Sha256::digest(label.as_bytes()).into()).expect(
            "a 32-byte SHA-256 digest is a valid P-256 scalar for this fixed set of test labels",
        ),
    )
}

fn signer(label: &str) -> Signer {
    Signer::from_seed(Sha256::digest(label.as_bytes()).into())
}

#[tokio::test]
async fn revoking_an_issuer_key_drops_it_from_the_trust_list() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let mut conn = db.owner().await?;

    let key = issuer("issuer-revoke");
    key.register(&mut conn).await?;
    let id = key.key_id().to_owned();

    // Live: in the trust list, not flagged revoked.
    let listed = |keys: &[(String, Vec<u8>, _)]| keys.iter().any(|(k, _, _)| *k == id);
    assert!(
        listed(&issuer_keys(&mut conn).await?),
        "live key is trusted"
    );
    assert!(!issuer_key_revoked(&mut conn, &id).await?);

    // Revoke: removed from the trust list, flagged, and the call reports it.
    assert!(
        revoke_issuer_key(&mut conn, &id).await?,
        "revoked a live key"
    );
    assert!(
        !listed(&issuer_keys(&mut conn).await?),
        "a revoked issuer key is no longer trusted: its vouchers and certificates are refused"
    );
    assert!(issuer_key_revoked(&mut conn, &id).await?);

    // Idempotent: a second revoke changes nothing and reports no live key.
    assert!(
        !revoke_issuer_key(&mut conn, &id).await?,
        "re-revoking an already-revoked key is a no-op"
    );

    // An unknown key id is simply not revoked.
    assert!(!issuer_key_revoked(&mut conn, "0000000000000000").await?);

    db.drop().await
}

#[tokio::test]
async fn rotating_the_issuer_key_keeps_the_old_key_trusted_until_it_is_revoked() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let mut conn = db.owner().await?;

    // Rotate: the old key stays, a new key is added. Both are live, so vouchers
    // signed by the old key are still honoured (they verify against the trust
    // list) while new vouchers are issued under the new key.
    let old = issuer("issuer-old");
    let new = issuer("issuer-new");
    old.register(&mut conn).await?;
    new.register(&mut conn).await?;
    let (old_id, new_id) = (old.key_id().to_owned(), new.key_id().to_owned());
    assert_ne!(old_id, new_id, "rotation introduces a distinct key");

    let trusted = |keys: &[(String, Vec<u8>, _)], id: &str| keys.iter().any(|(k, _, _)| k == id);
    let keys = issuer_keys(&mut conn).await?;
    assert!(
        trusted(&keys, &old_id),
        "old key stays trusted after rotation"
    );
    assert!(trusted(&keys, &new_id), "new key is trusted");

    // Once the old key is retired (revoked), only the new key is trusted.
    assert!(revoke_issuer_key(&mut conn, &old_id).await?);
    let keys = issuer_keys(&mut conn).await?;
    assert!(!trusted(&keys, &old_id), "retired key is no longer trusted");
    assert!(trusted(&keys, &new_id), "new key is still trusted");
    assert!(issuer_key_revoked(&mut conn, &old_id).await?);
    assert!(!issuer_key_revoked(&mut conn, &new_id).await?);

    db.drop().await
}

#[tokio::test]
async fn revoking_a_signing_key_flags_it_but_keeps_it_listed() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let mut conn = db.owner().await?;

    let key = signer("signer-revoke");
    key.register(&mut conn).await?;
    let id = key.key_id().to_owned();

    assert!(signing_keys(&mut conn).await?.contains_key(&id));
    assert!(!signing_key_revoked(&mut conn, &id).await?);

    assert!(
        revoke_signing_key(&mut conn, &id).await?,
        "revoked a live key"
    );
    assert!(
        signing_key_revoked(&mut conn, &id).await?,
        "flagged revoked"
    );
    // Unlike an issuer key, a signing key stays listed: its past receipts and
    // checkpoints must remain verifiable. Enforcement is at use (close-period
    // refuses to sign with it), not by dropping it from the list.
    assert!(
        signing_keys(&mut conn).await?.contains_key(&id),
        "a revoked signing key stays in the published list"
    );

    assert!(
        !revoke_signing_key(&mut conn, &id).await?,
        "re-revoking is a no-op"
    );
    assert!(!signing_key_revoked(&mut conn, "0000000000000000").await?);

    db.drop().await
}

#[tokio::test]
async fn the_append_only_guard_allows_only_revocation() -> TestResult {
    let Some(server) = Server::from_env()? else {
        return Ok(());
    };
    let db = server.migrated().await?;
    let mut conn = db.owner().await?;

    // The revocation trigger is the one exception to append-only. Everything
    // else on these tables stays forbidden, even for the owner: the key
    // material is immutable, revocation is one-way, and rows are never deleted.
    let key = signer("signer-tamper");
    key.register(&mut conn).await?;
    let id = key.key_id().to_owned();
    revoke_signing_key(&mut conn, &id).await?;

    let blocked = |r: Result<_, sqlx::Error>| match r {
        Err(sqlx::Error::Database(e)) => e.message().contains("append-only"),
        _ => false,
    };

    // Changing the key material is refused.
    assert!(
        blocked(
            sqlx::query("UPDATE signing_keys SET public_key = $1 WHERE key_id = $2")
                .bind(vec![0x11_u8; 32])
                .bind(&id)
                .execute(&mut conn)
                .await
        ),
        "the key material cannot be changed"
    );
    // Un-revoking is refused: revocation is one-way.
    assert!(
        blocked(
            sqlx::query("UPDATE signing_keys SET revoked_at = NULL WHERE key_id = $1")
                .bind(&id)
                .execute(&mut conn)
                .await
        ),
        "a revoked key cannot be un-revoked"
    );
    // Deleting the row is refused.
    assert!(
        blocked(
            sqlx::query("DELETE FROM signing_keys WHERE key_id = $1")
                .bind(&id)
                .execute(&mut conn)
                .await
        ),
        "a key row cannot be deleted"
    );

    db.drop().await
}
