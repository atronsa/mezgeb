# 0034. Secrets and key management: no secret in repo or image, delivered by the platform secrets manager; signing keys held and used in process with key IDs, rotation and revocation; KMS stores and delivers keys, HSM deferred

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-21 |
| Answers | Roadmap [3.12](../roadmap/phase-3-scale-and-integration/12-secrets-and-key-management.md) (objective, problem, concepts, tasks, HSM/KMS decision); [ADR-0018](0018-tamper-evidence.md) (receipt/checkpoint signing, key IDs); [ADR-0019](0019-offline-protocol-v1.md) (issuer key, vouchers); [ADR-0017](0017-authentication-and-authorization.md) (client credentials as hashes); [ADR-0033](0033-deployment-and-ci-cd.md) §1–§2 (no secret in the image; signature trust root); threat model [TM-14](../threat-model.md) |
| Implemented in | 3.12 (key revocation in the engine and CLI; the [secret inventory](../security/secrets.md); `deploy.sh` verify-before-run; DB hardening in [ADR-0035](0035-database-hardening.md)); moving secrets into a live secrets manager and a tested DB-password rotation drill run on the staging/reference environment |

## Context

"Protect the keys and credentials whose compromise means direct financial loss"
(roadmap §1). Two concrete losses frame it (roadmap §2): a leaked
**voucher-signing key** lets an attacker mint offline spending; leaked
**database credentials** bypass the API and its every check. The threat model
calls the first [TM-14](../threat-model.md) ("copies the receipt or voucher
signing key to forge receipts or offline allowances") and schedules its response
here.

Much of the groundwork is already laid, and this ADR is mostly about **naming
the model, closing the gaps, and deciding the HSM/KMS question** the roadmap
asks:

- The image already carries **no secret** ([ADR-0033](0033-deployment-and-ci-cd.md)
  §1): configuration is read from the environment, and clients/credentials live
  in the database. That is what lets one image be promoted across environments.
- Keys already carry **key IDs** (`key_id`, the first 8 bytes of the public
  key's SHA-256) and their public halves are published — in `signing_keys` and
  `offline_issuer_keys`, and over `GET /v1/keys` and
  `GET /v1/offline/issuer-keys` — so a verifier knows which key signed what
  ([ADR-0018](0018-tamper-evidence.md), [ADR-0019](0019-offline-protocol-v1.md)).
- Client credentials are never stored in the clear — only as Argon2id hashes —
  and revoking one ends its tokens at once ([ADR-0017](0017-authentication-and-authorization.md), 2.08).

What is missing, and what this step adds: a way to **retire a compromised key**;
a single **record** of every secret with its owner, location and rotation (the
acceptance criterion); a decision on **where key material lives and whether it is
an HSM/KMS**; **verify-before-run** at the deploy edge, the trust root
[ADR-0033](0033-deployment-and-ci-cd.md) §2 left thin; and **DB hardening**
(ADR-0035).

The service is still **not in production**: there is no live secrets manager to
point at yet. So, as in 3.04/3.06/3.09/3.10/3.11, this step builds the
*mechanism* — revocation, the inventory, the verify hook, the hardening config
and runbooks — and the parts that need a running environment (secrets actually
served by AWS Secrets Manager; a timed DB-password rotation drill) **run on the
staging/reference environment**.

## Decision

### 1. No secret in the repo or image; the platform secrets manager delivers them at runtime

The contract is already "configuration from the environment"
([ADR-0033](0033-deployment-and-ci-cd.md) §1), and it stays the app's only
contract — the service reads env vars and key **files**, and knows nothing about
any particular manager. In a deployed environment, those values are populated by
the platform's secrets manager: on AWS, **AWS Secrets Manager** for the secrets
(database DSNs, the two key files) and **Parameter Store** for non-secret
configuration (`MEZGEB_LISTEN`, chart path, timeouts, limits). Secrets are
injected as environment variables or mounted files at start; nothing is written
to the repository or the image. The development defaults in `db/init/*.sql` and
`deploy/signing.dev.hex` are local-only and refused in production. Choosing the
specific manager and wiring the injection is deferred to the AWS environment; no
app change is needed when it arrives, because the contract does not change.

### 2. Signing keys are held and used in process; a KMS stores and delivers them; signing in a KMS and an HSM are rejected for now

Receipts and checkpoints are signed **on the posting hot path** — every entry
gets a signed receipt ([ADR-0018](0018-tamper-evidence.md)), and group commit
([ADR-0022](0022-group-commit-batching.md)) is about pushing that path's
throughput up. A per-signature **network round-trip to a KMS "sign" API** would
put a remote call in the middle of every posting: it would dominate latency and
cap throughput at the KMS's rate, for a ledger whose whole design is local,
ordered, fast commits. So the keys are **loaded into the process** and signing
is local, as it is today.

What a KMS (or the secrets manager) does provide is **custody and delivery**: it
holds the key seed encrypted at rest, delivers it to the service at start under
an IAM identity, and logs access — which is exactly TM-14's "keys in a key
management service, never in the database, code or environment files; access
logged." The key never touches the repository, the image, or a developer's
machine in production.

An **HSM** (hardware custody, non-exportable keys, sign-only) is **deferred**
until a regulator or a partner bank requires it. It would force signing into the
device and reintroduce the per-signature round-trip this decision exists to
avoid, at hardware cost, with no driver today. The trigger to revisit is a
written requirement for hardware key custody.

### 3. Rotation without downtime, and revocation, built on key IDs and a trust list

Because every signature carries its `key_id` and verifiers trust a **list** of
published public keys, rotation needs no downtime and no flag day:

- **Rotate** by generating a new key, registering it (its public half joins the
  list), and pointing the service at it. Both keys are now trusted, so artifacts
  signed by the **old** key still verify — offline vouchers already issued stay
  valid until they expire — while **new** artifacts use the new key. The old key
  is retired once nothing it signed is still in flight.
- **Revoke** (this step) when a key may be compromised. The two kinds differ:
  - An **issuer key** authorises *future* value (vouchers, device certs), so a
    revoked issuer key is **dropped from the published trust list** and its
    vouchers and certificates are no longer honoured. Outstanding vouchers die
    with it — rotate and re-issue.
  - A **signing key** verifies *past* history (receipts, checkpoints), so a
    revoked signing key **stays listed** (its earlier signatures must remain
    verifiable) but is refused for signing **new** checkpoints (`close-period`
    checks it). New history uses a fresh key.

  Revocation is a one-way `revoked_at` transition on the two key tables. Those
  tables are append-only (INV-9); migration 0027 replaces each no-change trigger
  with one that permits **only** that single transition and still rejects
  changing key material, un-revoking and `DELETE`. Revocation is an owner-only
  `UPDATE`, exposed as `mezgeb-cli key revoke` and `mezgeb-cli offline key
  revoke`.

This is the tested response TM-14 (and the exit gate) require, and it reuses the
key-ID and trust-list machinery already in place.

### 4. Verify-before-run binds the release trust root

[ADR-0033](0033-deployment-and-ci-cd.md) §2 produces an SBOM and a **keyless**
image signature (a short-lived OIDC identity via Fulcio/Rekor — no long-lived
signing key to store or rotate, which is itself a security property) and left
*enforcement* to this step. `scripts/deploy.sh` now **verifies the signature and
the expected provenance before it runs an image** (the `verify_image` hook
3.11 left as a no-op), so an image this pipeline did not build is refused at the
deploy edge. Adopting a **managed KMS signing key** for releases instead of the
keyless identity is an available alternative, deferred unless a policy requires a
named signing key; keyless provenance is the default because there is no key to
leak.

### 5. Database hardening and the role-grant review are ADR-0035

TLS + `scram-sha-256` + restrictive `pg_hba`, the app role as a non-superuser
that cannot `ALTER`/`TRUNCATE`/disable triggers, and the review of every role's
grants are their own decision, [ADR-0035](0035-database-hardening.md), built in
this step. They answer the second loss in §2 (leaked DB credentials) and
[TM-08](../threat-model.md)/[TM-11](../threat-model.md).

### 6. Every secret is recorded, with a tested rotation

The [secret inventory](../security/secrets.md) lists every secret and key with
its owner, location, rotation procedure and whether that rotation is tested —
the acceptance criterion. Key rotation and revocation are tested in the engine
(`key_revocation.rs`); client-credential revocation is tested from 2.08; DB
password rotation has a documented procedure whose timed drill runs on staging.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Secrets from the env/secrets-manager; keys in process with key IDs, rotation and revocation; KMS for custody; HSM deferred** | Keeps the one-image, config-from-env contract; signing stays on the fast local path; compromise has a tested response; custody and access-logging satisfy TM-14 without the hot-path cost | The live secrets-manager wiring and a DB-password rotation drill need an environment, so they are parked; in-process keys are in process memory (mitigated by custody, non-root container, no secret at rest) |
| Sign receipts/checkpoints **in** a KMS/HSM (sign API per signature) | Key never leaves the device; strongest custody | A network round-trip on **every** posting — dominates latency, caps throughput at the KMS rate; defeats the local-commit design and ADR-0022; no regulatory driver today |
| Secrets in environment **files** on the host (`.env`) | Simple, no manager | Secrets at rest on disk, easy to leak into backups, logs or images; no access log, no central rotation; exactly what §1 avoids |
| Secrets baked into the image per environment | No runtime dependency | A secret in the artifact, and a different image per environment — breaks promote-by-digest ([ADR-0033](0033-deployment-and-ci-cd.md) §1) |
| Adopt a managed KMS signing key for release signatures now | A named, auditable signing identity | A long-lived key to store and rotate; keyless OIDC provenance already proves the build with nothing to leak; defer until a policy names it |
| No revocation, rotation only | Less to build | A compromised key keeps being honoured until every artifact it signed expires — unacceptable for a minting key; TM-14 asks for rejection |

## Consequences

**Positive:** the one-image, config-from-env contract is unchanged, so secrets
move to a manager with no code change; signing stays on the fast local path; a
compromised key can be **rejected**, not just waited out, with rotation that
needs no downtime because verifiers trust a list of key-IDed keys; every secret
has a recorded owner, location and rotation, and the key rotations are tested;
and a release image is verified before it runs. TM-14 moves from "scheduled" to
"has a tested response."

**Negative:** in-process keys live in process memory (contained by custody, a
non-root container, and no secret at rest, but not hardware-isolated); an HSM, if
a regulator later requires one, will mean revisiting §2 and accepting the
hot-path cost; and the two environment-dependent proofs (secrets served by a
live manager; a timed DB-password rotation drill) cannot be closed on a laptop
and are parked on the staging/reference environment, as in 3.04/3.06/3.09/3.10/3.11.

**Makes out of date:** a secret inventory appears
([docs/security/secrets.md](../security/secrets.md)); key revocation appears in
the engine and `mezgeb-cli` (migration 0027; `key revoke`, `offline key
revoke`); `scripts/deploy.sh` gains verify-before-run; DB hardening lands as
[ADR-0035](0035-database-hardening.md); and key-rotation runbooks appear
([docs/runbooks/key-rotation.md](../runbooks/key-rotation.md)).
