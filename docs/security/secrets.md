# Secret inventory

[Security](README.md) · Decision: [ADR-0034](../adr/0034-secrets-and-key-management.md) · Step: [3.12](../roadmap/phase-3-scale-and-integration/12-secrets-and-key-management.md)

Every secret and key whose compromise means direct financial loss or
impersonation, with its owner, where it lives, how it is rotated, and whether
that rotation is tested. This is the step 3.12 acceptance record: each row has
an **owner**, a **location**, a **rotation procedure** and a **tested
rotation**.

A secret is never committed to the repository or baked into the image
([ADR-0033](../adr/0033-deployment-and-ci-cd.md) §1): configuration is read from
the environment at runtime, and client credentials live in the database as
hashes. In a deployed environment the values below are delivered by the
platform's secrets manager (AWS Secrets Manager for secrets, Parameter Store for
non-secret config — [ADR-0034](../adr/0034-secrets-and-key-management.md) §1);
the development defaults in `db/init/*.sql` and `deploy/signing.dev.hex` are for
local use only and are refused in production.

"Owner" is the role responsible, not a person. Rotation runbooks are in
[docs/runbooks/key-rotation.md](../runbooks/key-rotation.md).

## Keys (key material)

| Secret | Protects | Owner | Location | Rotation | Tested rotation |
|---|---|---|---|---|---|
| **Ed25519 signing key** (`MEZGEB_SIGNING_KEY_FILE`) | Receipt and checkpoint signatures (INV-26, [ADR-0018](../adr/0018-tamper-evidence.md)) | Platform operator | Secrets manager → file read at start; **public** half in `signing_keys` by `key_id` | Generate a new key (`mezgeb-cli key generate`), register it, point `MEZGEB_SIGNING_KEY_FILE` at it, restart. The old key stays listed so its past signatures verify; `mezgeb-cli key revoke` if compromised | **Yes** — `key_revocation.rs`: a revoked key is rejected for new checkpoints; the old key stays verifiable |
| **P-256 offline issuer key** (`MEZGEB_OFFLINE_ISSUER_KEY_FILE`) | Offline voucher and device-certificate signatures ([ADR-0019](../adr/0019-offline-protocol-v1.md)) | Platform operator | Secrets manager → file read at start; **public** half in `offline_issuer_keys` by `key_id` | Generate a new key (`mezgeb-cli offline key generate`), register it, switch, re-issue. Old vouchers stay valid until they expire while the old key is still trusted; `mezgeb-cli offline key revoke` drops a compromised key from the trust list | **Yes** — `key_revocation.rs`: rotation keeps the old key trusted until revoked, then only the new; a revoked key's vouchers are rejected |

Both keys are held and used **in process**: receipts and checkpoints are signed
on the posting hot path, so a per-signature network call to a KMS is not viable
([ADR-0034](../adr/0034-secrets-and-key-management.md) §2). The secrets manager
(or KMS, where it can export/deliver the seed) stores and delivers the key; it
is not asked to sign. An HSM is deferred unless a regulator requires one.

## Database credentials

Each role logs in with its own password; the app role is **not** a superuser
and cannot run DDL, `TRUNCATE`, or disable triggers (enforced by grants and
triggers — see [grant guards](../../crates/engine/tests/grants.rs)).

| Secret | Protects | Owner | Location | Rotation | Tested rotation |
|---|---|---|---|---|---|
| **`mezgeb_app` password** (in `MEZGEB_DATABASE_URL`) | The service's own database access (narrow grants) | Operator / DBA | Secrets manager → `MEZGEB_DATABASE_URL`; dev default in `db/init/01-roles.sql` | `ALTER ROLE mezgeb_app PASSWORD`, update the secret, rolling restart | Procedure in key-rotation runbook; drill parked on staging |
| **`mezgeb_readonly` password** (in `MEZGEB_METRICS_DATABASE_URL`) | The `/metrics` financial scrape (read-only) | Operator / DBA | Secrets manager → `MEZGEB_METRICS_DATABASE_URL`; dev default in `db/init/01-roles.sql` | As above | Procedure in runbook; drill parked on staging |
| **`mezgeb_owner` password** | Running migrations (owns the schema) | Operator / DBA | Secrets manager, used by the deploy/migrate step only; dev default in `db/init/01-roles.sql` | As above | Procedure in runbook; drill parked on staging |
| **`mezgeb_verifier` password** | `verify --chain` / `--full` jobs | Operator / DBA | Secrets manager; dev default in `db/init/02-verifier.sql` | As above | Procedure in runbook; drill parked on staging |
| **`mezgeb_admin` password** | Client, credential and key administration (`mezgeb-cli`) | Operator / DBA | Secrets manager; dev default in `db/init/03-admin.sql` | As above | Procedure in runbook; drill parked on staging |

## Client-held and ephemeral

| Secret | Protects | Owner | Location | Rotation | Tested rotation |
|---|---|---|---|---|---|
| **API client credentials** | A client's authenticated access (TM-01) | Each client | Held by the client; the server keeps only an **Argon2id hash** ([ADR-0017](../adr/0017-authentication-and-authorization.md)) — no plaintext at rest | Issue a new credential, revoke the old; revoking ends its tokens at once (2.08) | **Yes** — `revoked_credentials_and_disabled_clients_stop_at_once` |
| **Release image signature** | Proving a release image is one CI built (TM-14 supply chain) | CI | Keyless: a short-lived OIDC identity (Fulcio/Rekor), **no stored key** ([ADR-0033](../adr/0033-deployment-and-ci-cd.md) §2); `deploy.sh` verifies before run ([ADR-0034](../adr/0034-secrets-and-key-management.md) §3) | N/A — the identity is ephemeral per build; nothing to rotate | N/A |

## Not a secret

| Value | Note |
|---|---|
| `deploy/signing.dev.hex` (development signing key) | **Published** in the repository. The service refuses it unless `MEZGEB_ALLOW_DEVELOPMENT_KEY=true` (F-05, fixed 2.16). Never used in production |
| `MEZGEB_LISTEN`, `MEZGEB_CHART`, timeouts, pool sizes, limits | Non-secret configuration; in a deployed environment these come from Parameter Store, not the secrets manager |
