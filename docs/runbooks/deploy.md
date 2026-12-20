# Runbook: Deploying a New Version

[Runbooks](README.md) · Code: [`scripts/deploy.sh`](../../scripts/deploy.sh), [`deploy/deploy.compose.yaml`](../../deploy/deploy.compose.yaml), [`crates/api/src/health.rs`](../../crates/api/src/health.rs), [`crates/cli/src/migrate_lint.rs`](../../crates/cli/src/migrate_lint.rs) · Step: [3.11](../roadmap/phase-3-scale-and-integration/11-deployment-and-ci-cd.md) · Decision: [ADR-0033](../adr/0033-deployment-and-ci-cd.md)

A release is **one immutable image**, built once by CI from a tagged commit and
promoted unchanged — by its digest — dev → staging → prod. A deploy runs the
new version beside the old one, shifts traffic only once the new one reports
ready, and rolls back on its own if it does not. Most outages come from
deploys, especially schema migrations on tables that cannot be locked; the
pieces below exist so this one cannot cause one.

| | |
|---|---|
| Who | The on-call operator |
| When | Any time a new version ships; a schema change adds a migration |
| Takes | A minute or two once the image is built |
| Commands | `mezgeb-cli migrate --lint`, `scripts/deploy.sh`, `cosign verify` |
| Connects as | `mezgeb_owner` for migrations; the service runs as `mezgeb_app` |
| Safe to repeat | Yes: migrations are idempotent, and a re-run redeploys the same image |

## 1. Before you merge: migrations must be lock-safe

Every schema change is **expand/contract** and **lock-safe** (ADR-0033 §3), and
CI enforces it with the migration linter:

```sh
mezgeb-cli migrate --lint          # reads migrations/, no database
```

The linter refuses the DDL that locks or rewrites a big table or breaks a
still-running old version: a non-`CONCURRENTLY` index on an existing table,
`ADD COLUMN NOT NULL` without a constant default, `ALTER COLUMN TYPE`,
`SET NOT NULL`, `DROP COLUMN`/`DROP TABLE`, `RENAME`, `CONCURRENTLY` without a
`-- no-transaction` header, and a migration on an existing table that does not
`SET lock_timeout`. Split a destructive change across two releases: **expand**
(add the new shape; both the old and new versions tolerate it), ship, then
**contract** (remove the old shape once no running version reads it).

If the linter flags a statement that is genuinely safe (for example an index on
a table that is still empty at that point), waive **that rule** on the line
above the statement, with a reason:

```sql
-- mezgeb:lint-allow index-concurrently: table created two statements above, still empty
CREATE INDEX … ON new_table (…);
```

The waiver is in the diff and is reviewed like any other change. Migrations
through **0025** predate this policy and are grandfathered; it applies from
0026 on.

## 2. Build and sign the image (CI)

Tagging `vX.Y.Z` runs the [release workflow](../../.github/workflows/release.yml):
it builds the image once, pushes it to GHCR **by digest**, generates an SPDX
SBOM, **signs the image** and **attests the SBOM** (keyless, via the workflow's
GitHub identity), and cuts a GitHub Release with notes
([template](../../.github/RELEASE_NOTES_TEMPLATE.md)) and the SBOM.

**Verify the signature before running the image** (the job summary prints this
with the exact digest):

```sh
cosign verify ghcr.io/<owner>/<repo>@<digest> \
  --certificate-identity-regexp '^https://github.com/<owner>/<repo>' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

> Binding signing to a managed key (KMS/HSM) and enforcing verify-before-run
> automatically at the deploy edge is [step 3.12](../roadmap/phase-3-scale-and-integration/12-secrets-and-key-management.md).
> Until then, verify by hand.

## 3. Deploy

The deploy stack (the database and the reverse proxy — the pieces that stay up
across a deploy) runs from [`deploy/deploy.compose.yaml`](../../deploy/deploy.compose.yaml);
the `mezgeb-api` blue/green colours are started and swapped by the script.

```sh
docker compose -f deploy/deploy.compose.yaml up -d      # once: db + proxy

export MEZGEB_OWNER_URL=postgres://mezgeb_owner:…@postgres:5432/mezgeb
export MEZGEB_APP_URL=postgres://mezgeb_app:…@postgres:5432/mezgeb
scripts/deploy.sh --image ghcr.io/<owner>/<repo>@<digest>
```

`deploy.sh` (ADR-0033 §5), in order:

1. **migrate** as `mezgeb_owner` — safe while the old version serves, because
   the migrations are expand/contract and lock-safe;
2. **start** the inactive colour beside the live one;
3. **gate** on the new colour's `/readyz` until it is ready (within
   `READY_DEADLINE`, 60s by default);
4. **promote** — repoint the proxy and reload it gracefully (old connections
   drain), then re-check through the swap;
5. **retire** the old colour (kept on its slot as the rollback target).

A good result ends with `deploy complete: serving <colour> on :8080`.

### Readiness

- **`/healthz`** — liveness; the process is up. A failing `/healthz` means
  *restart me*. It does **not** touch the database, so a database blip does not
  restart every replica.
- **`/readyz`** — readiness; the database is reachable and the schema is at
  least the version this build expects. A failing `/readyz` means *do not send
  me traffic yet*. During a deploy the old version briefly sees a newer schema
  (migrations run before the new container starts) and stays ready — correct,
  because every migration is expand/contract.

## 4. Rollback

The deploy rolls back on its own:

- if the new colour never passes readiness, nothing shifts — the old version
  keeps all traffic, and the new container is stopped;
- if readiness regresses right after the flip, traffic goes back to the
  still-running old colour.

To flip back deliberately, to the previous colour:

```sh
scripts/deploy.sh --rollback
```

A **rollback does not undo a migration**. Because migrations are expand/contract,
the previous version is still correct against the migrated schema — that is what
makes code rollback always safe. A *contract* migration is removed only in a
later, separate release; a release note flags when a rollback past it needs the
operator to act.

## 5. Acceptance and the staging environment — on the reference environment

Two things need a continuously running environment and are performed on the
staging/reference stack (as the 3.04 rehearsal, the 3.06 million-event run, the
3.09 alert drill and the 3.10 restore drills are):

- **Acceptance** — a **zero-downtime deploy under sustained load**: drive steady
  traffic through the proxy (for example `mezgeb-bench` or a load generator
  against `:8080`), deploy N → N+1 and then roll back to N, and confirm **no
  failed request** across both cut-overs. The proxy's `deploy` access log
  (`$status … -> $mezgeb_backend`) is the evidence of which colour served each
  request and that none failed.
- **Exit gate** — the **staging environment runs continuously**: the deploy
  stack stays up, and promotions happen on it rather than by rebuilding per
  environment.

The tooling to do both is in place; the runs are parked until the AWS staging
stack exists (see the step-3 status). Record the acceptance run's evidence under
`docs/evidence/` when it is done.
