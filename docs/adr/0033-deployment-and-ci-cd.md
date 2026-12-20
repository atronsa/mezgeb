# 0033. Deployment and CI/CD: one immutable, signed image promoted dev→staging→prod; expand/contract migrations gated by a lock-safe-DDL linter; zero-downtime deploys health-gated with automatic rollback

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-20 |
| Answers | Roadmap [3.11](../roadmap/phase-3-scale-and-integration/11-deployment-and-ci-cd.md) (all sections); [ADR-0001](0001-separate-service-own-database.md) (one service, one database); [ADR-0024](0024-monthly-partitioning-and-global-keys.md) and [3.04](../roadmap/phase-3-scale-and-integration/04-partitioning-and-archival.md) (migration rehearsal); [ADR-0018](0018-tamper-evidence.md) (no secret baked in the image); [ADR-0031](0031-observability-pull-based-prometheus.md) (readiness and deploy signals) |
| Implemented in | 3.11 (migration linter, deploy script with health checks and rollback, release workflow with SBOM and signing, rehearsal CI job); the zero-downtime-under-load demonstration and the continuously-running staging environment run on the staging/reference environment |

## Context

"Most production incidents are caused by deployments, especially schema
migrations on tables that can't be locked" (roadmap §2). This ledger makes that
risk sharper than usual, because the two biggest tables — `journal_entries` and
`journal_lines` — are append-only, hash-chained ([ADR-0018](0018-tamper-evidence.md))
and now month-partitioned ([ADR-0024](0024-monthly-partitioning-and-global-keys.md)),
and they only grow. A migration that takes an `ACCESS EXCLUSIVE` lock on one of
them, or that rewrites it, stalls every posting for the duration: for a money
service that is an outage, and a long one.

The service is a [single deployable](0001-separate-service-own-database.md) (the
`mezgeb-api` binary, with `mezgeb-cli` for the operator) against one PostgreSQL
database. It is **not yet in production**: there is no live environment to deploy
to today. So this step builds the deployment *machinery* — the image, the
pipeline, the migration safety net, the deploy script — and proves it at the
level a laptop and CI allow; the parts that need a running environment (a
zero-downtime deploy demonstrated under sustained load; a staging environment
that runs continuously) are built here but **run on the staging/reference
environment**, in the same way the 3.04 rehearsal, the 3.06 million-event run,
the 3.09 alert-firing drill and the 3.10 restore drills are.

The goal, in one line from the roadmap: **ship changes safely, repeatably and
reversibly.**

## Decision

### 1. One immutable image, built once, promoted by digest dev→staging→prod

A release is a single container image, built once by CI from a tagged commit and
then **promoted unchanged** — by its content digest, not a floating tag —
through dev, then staging, then production. The same bytes that passed staging
are what run in production; nothing is rebuilt per environment.

The image is the multi-stage, non-root, minimal one the `Dockerfile` already
produces: a `debian:trixie-slim` runtime with only the two binaries and the
chart files, running as an unprivileged user. **No secret and no
environment-specific value is baked in** — configuration comes from the
environment (`crates/api/src/config.rs`) and clients/credentials live in the
database ([ADR-0018](0018-tamper-evidence.md)). That is precisely what lets one
image be promoted across environments.

### 2. Every release is accompanied by an SBOM and a signature

CI generates a Software Bill of Materials (SBOM) for the image and **signs the
image** so a deployer can verify, before running it, that the artifact is one
this pipeline built from a known commit and has not been tampered with. The
signature is keyless/provenance-based in CI today; binding the signing identity
to a managed key (KMS/HSM) and enforcing *verify-before-run* at the deploy edge
is [3.12](../roadmap/phase-3-scale-and-integration/12-secrets-and-key-management.md)
(secrets and key management) — this step produces the SBOM and the signature and
records the release's inputs; 3.12 hardens the trust root.

### 3. Schema changes are expand/contract, and lock-safe

Every migration is **backward-compatible across one version step**: the running
version N and the next version N+1 must both work against the schema as it stands
during the deploy. A change is split across releases — **expand** (add the new
shape, both versions tolerate it), then **contract** (a later release removes the
old shape once nothing reads it) — never a single release that both adds a column
the old code cannot see and removes one the old code still writes.

Within a migration, DDL must not take a long or exclusive lock on a big table:

- indexes on existing tables are built `CONCURRENTLY`;
- every migration sets a short `lock_timeout` (and, where it waits on a lock,
  retries rather than blocking postings indefinitely), so a migration that cannot
  get its lock quickly **fails fast** instead of stalling the service;
- no table rewrite: no `ADD COLUMN ... NOT NULL` with a volatile default on a
  populated table, no `ALTER COLUMN ... TYPE` that rewrites, no `SET NOT NULL`
  without a validated `CHECK` first;
- no destructive change (`DROP COLUMN`, `DROP TABLE`, `DROP NOT NULL` → re-add)
  in the same release whose old code still depends on it.

This is a rule about *how* migrations are written; §4 is what stops the rule from
being forgotten.

### 4. A migration linter enforces §3 in CI; the only override is an annotated, reviewed allow

A linter (`mezgeb-cli migrate --lint`, also run as its own CI job) reads every
`migrations/*.up.sql` and **rejects** the unsafe patterns of §3 before they can
merge. An unsafe migration in a pull request fails CI — that is the step's §5
test, and it is itself tested by a fixture migration that the linter must reject.

A pattern the linter flags is sometimes genuinely safe (e.g. an index on a table
that is still empty at that point in the migration order, or a rewrite on a table
known to be tiny). The **only** way past the linter is an explicit annotation on
the offending statement:

```sql
-- mezgeb:lint-allow <rule>: <reason>
```

which names the rule being waived and why. The allow is in the diff, so it is
reviewed like any other change; a silent override is impossible. This keeps the
linter strict by default without making it a wall that forces people to disable
it wholesale.

### 5. A zero-downtime deploy is a health-gated swap with automatic rollback

`scripts/deploy.sh` performs the deploy as: run migrations (N+1's are
expand-only and lock-safe by §3–§4, so they are safe to apply while N is serving),
start the N+1 container **beside** N, poll its readiness endpoint until it reports
healthy (process up, database reachable, schema at the expected version), shift
traffic to N+1, and retire N. **If readiness does not go green within the
deadline, or health regresses during the cut-over, the script rolls back**: it
leaves (or restores) traffic on N and stops N+1. Because migrations are
expand/contract, N is still correct against the migrated schema throughout, so
rollback is always to a working version — the contract step is a *separate, later*
deploy, never part of a rollback.

The API gains a liveness endpoint (`/healthz`) and a readiness endpoint
(`/readyz`, which checks database connectivity and the applied migration version);
these are unauthenticated, cheap, and reuse the observability signals of
[ADR-0031](0031-observability-pull-based-prometheus.md).

### 6. Migrations are rehearsed against a production-sized copy

Before a migration is trusted against real, years-old data it is rehearsed at
scale: the 3.04 rehearsal harness (`mezgeb-bench rehearse`) loads synthetic
history, applies the migrations, and runs a **full** balance+chain verify. CI runs
a **modest-size** rehearsal on every change, to prove migrations complete and
verify clean end to end; the **production-sized, timed** rehearsal — whose
duration is the real maintenance-window estimate — runs on pinned reference
hardware, exactly as [ADR-0024](0024-monthly-partitioning-and-global-keys.md)
established, because only there do the absolute numbers mean anything.

### 7. CI is the gate; publishing to the shared workspace is separate

The CI pipeline (`fmt`, `clippy`, unit/property/DB/concurrency tests, the
contract smoke collection, `cargo deny`/`cargo audit`, the simulator, the
migration linter and the rehearsal) must pass before a change can merge. It
**validates**; it does not deploy. Promotion between environments (§1) is a
deliberate, separate action (`deploy.sh` against a chosen environment), so a green
build is never by itself a production change.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Immutable image promoted by digest + expand/contract + linter + health-gated deploy with rollback** | Same artifact everywhere; migrations provably lock-safe; rollback always lands on a working version; the unsafe-migration failure mode this step exists to prevent is caught in CI | More discipline per change (two releases for a destructive change); the live zero-downtime proof needs an environment, so it is parked |
| Rebuild per environment | Simpler pipeline | The thing tested is not the thing shipped; defeats the point of staging |
| Trust reviewers to write safe migrations, no linter | No tool to build | This is exactly the human error — a forgotten `CONCURRENTLY`, a stray `NOT NULL` — that causes the outages §2 names; a rule nobody enforces decays |
| Blue/green with a full second database | Instant rollback of data too | Doubles the database footprint for a pre-launch ledger; expand/contract gives safe rollback of *code* against one database without it, and DR already covers data (ADR-0032) |
| A migration framework's built-in "safe mode" (e.g. a managed tool) | Off-the-shelf | Another dependency and runtime; the rules here are few and specific, and a linter over our own SQL keeps the migrations plain `.up.sql`/`.down.sql` files reviewable in git |
| Recreate-and-cut-over (stop N, migrate, start N+1) | Simplest script | Downtime on every deploy — the opposite of the acceptance criterion |

## Consequences

**Positive:** a change ships as one signed artifact that is identical across
environments; migrations cannot merge if they would lock or rewrite a big table,
because the linter refuses them; a deploy that goes wrong rolls back to a version
that is still correct against the migrated schema, automatically; and the whole
pipeline is the merge gate, kept separate from the act of deploying. The
acceptance criterion — a zero-downtime deploy under load — becomes a *demonstration
of machinery that is already safe by construction*, not a hope.

**Negative:** destructive schema changes take two releases (expand, then contract),
which is more process; the linter will occasionally flag a safe statement and need
an annotated allow; and the two criteria that need a live environment (zero-downtime
under load; staging running continuously) cannot be closed on a laptop — they are
built now and run on the staging/reference environment, so this ADR, like 3.04,
3.06, 3.09 and 3.10, leaves a RUN parked on that environment.

**Makes out of date:** a migration linter appears (`mezgeb-cli migrate --lint`) and
becomes a required CI job; `scripts/deploy.sh` and a deploy runbook appear; the API
gains `/healthz` and `/readyz`; a release workflow emits an SBOM and a signature and
a release-notes template; and the signing trust root is left deliberately thin for
[3.12](../roadmap/phase-3-scale-and-integration/12-secrets-and-key-management.md) to
harden with managed keys and verify-before-run.
