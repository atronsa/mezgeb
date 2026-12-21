# Runbook: Key and Secret Rotation

[Runbooks](README.md) · Code: [`crates/cli/src/chain.rs`](../../crates/cli/src/chain.rs), [`crates/cli/src/offline.rs`](../../crates/cli/src/offline.rs), [`crates/engine/src/signing.rs`](../../crates/engine/src/signing.rs), [`crates/engine/src/offline.rs`](../../crates/engine/src/offline.rs) · Step: [3.12](../roadmap/phase-3-scale-and-integration/12-secrets-and-key-management.md) · Decision: [ADR-0034](../adr/0034-secrets-and-key-management.md)

How to rotate — and, on compromise, revoke — every key and secret in the
[secret inventory](../security/secrets.md): the signing key (receipts and
checkpoints), the offline issuer key, API client credentials, and the database
passwords.

| | |
|---|---|
| Who | The operator's administrator |
| Connects as | `mezgeb_owner` for key revocation (an owner-only `UPDATE`); `mezgeb_admin` for credentials; the DBA for passwords |
| Takes | Rotation, seconds plus a restart; revocation applies at once |

## How keys rotate without downtime

Every signature carries a **key ID** (`key_id`, the first 8 bytes of the public
key's SHA-256), and verifiers trust a **list** of published public keys
([ADR-0018](../adr/0018-tamper-evidence.md), [ADR-0019](../adr/0019-offline-protocol-v1.md)).
So a key is rotated by adding a new one beside the old: both are trusted, old
signatures still verify, new ones use the new key. A key's public half is
registered automatically the first time it signs — there is nothing to load by
hand.

**Rotation** (planned) and **revocation** (on compromise) are different:
rotation leaves the old key trusted until nothing it signed is in flight;
revocation stops trusting it now. The two key kinds also differ, because one
authorises the future and the other verifies the past — see each section.

## Rotate the signing key (receipts and checkpoints)

The Ed25519 signing key signs every receipt and every checkpoint. The same key
is both; "checkpoint key" and "receipt key" are one key.

```sh
# 1. Generate a new key (writes a hex seed to a file that must not exist yet).
mezgeb-cli key generate --out /secrets/signing.next.hex

# 2. Put it in the secret store and point the service at it.
#    MEZGEB_SIGNING_KEY_FILE=/secrets/signing.next.hex

# 3. Restart the service (a health-gated deploy, docs/runbooks/deploy.md).
```

The new key registers itself the first time it signs (the next receipt or
checkpoint). The **old** key stays in `signing_keys`, so every receipt and
checkpoint it signed **still verifies** — do not remove it. Confirm the new key
is in use and the chains still verify:

```sh
mezgeb-cli verify --chain          # connects as mezgeb_verifier
curl -s https://ledger.example/v1/keys   # the new key_id appears in the list
```

### If the signing key may be compromised

A compromised signing key must not sign **new** history. Revoke it (it stays
listed so its earlier, legitimate signatures still verify) and rotate to a
fresh key as above.

```sh
# Connects as mezgeb_owner.
mezgeb-cli key revoke --key-id <old-key-id>
```

`close-period` then **refuses** to sign a new checkpoint with the revoked key
([ADR-0034](../adr/0034-secrets-and-key-management.md) §3). Generate and switch
to a new key before the next close, or the close cannot sign.

## Rotate the offline issuer key (vouchers and device certificates)

The P-256 issuer key signs offline device certificates and vouchers.

```sh
# 1. Generate a new issuer key.
mezgeb-cli offline key generate --out /secrets/issuer.next.hex

# 2. Put it in the secret store and point the service at it.
#    MEZGEB_OFFLINE_ISSUER_KEY_FILE=/secrets/issuer.next.hex

# 3. Restart the service.
```

The new key registers on first use. The **old** key stays in the trust list, so
**vouchers already issued under it stay valid until they expire** — devices
re-register and new vouchers use the new key. Let the old key age out over the
longest voucher lifetime, then revoke it to retire it cleanly.

### If the issuer key may be compromised

A compromised issuer key can mint spending, so it must stop being honoured **at
once** — do not wait for vouchers to expire. Revoking it drops it from the
published trust list, so devices and payees reject its vouchers and
certificates. Outstanding legitimate vouchers die with it; re-issue after
rotating.

```sh
# Connects as mezgeb_owner. Audited as offline.key.revoke.
mezgeb-cli offline key revoke --key-id <old-issuer-key-id>
```

Verify the revoked key is gone from the trust list:

```sh
curl -s https://ledger.example/v1/offline/issuer-keys   # revoked key_id absent
```

## Rotate API client credentials

Credentials are rotated and revoked with `mezgeb-cli credential` as the
[clients-and-credentials runbook](clients-and-credentials.md) describes: issue a
new credential for the actor, hand it over through the client's secret store,
then revoke the old one — revocation ends its tokens at once (2.08). A leaked
secret is revoked immediately, not rotated gently.

## Rotate a database password

Each role (`mezgeb_app`, `mezgeb_readonly`, `mezgeb_owner`, `mezgeb_verifier`,
`mezgeb_admin`) logs in with its own password ([ADR-0035](../adr/0035-database-hardening.md)).
To rotate one, as the DBA:

```sql
ALTER ROLE mezgeb_app PASSWORD 'new-secret';   -- stored as scram-sha-256
```

Then update the matching secret in the store (for `mezgeb_app`, the password in
`MEZGEB_DATABASE_URL`; for `mezgeb_readonly`, `MEZGEB_METRICS_DATABASE_URL`) and
do a rolling restart so new connections pick it up. PostgreSQL keeps existing
connections; only new ones use the new password, so there is no outage. Rotate
the service roles on a schedule, and any role at once if its password may have
leaked.

## After any rotation

- `mezgeb-cli verify --chain` is clean (signatures still verify under the
  trust list).
- The expected `key_id` appears in `/v1/keys` or `/v1/offline/issuer-keys`, and
  a revoked one is absent.
- The [secret inventory](../security/secrets.md) still matches reality: owner,
  location, and this procedure.
