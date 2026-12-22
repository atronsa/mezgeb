# Shadow mode

[Client migration](README.md) · Decisions: [ADR-0038](../adr/0038-shadow-mode.md) · Runbook: [shadow-mode](../runbooks/shadow-mode.md)

Shadow mode runs Mezgeb alongside the old ledger on live traffic, with no user
impact, and compares the two until they agree (step 3.15). It is phases 2–3 of
the cutover ([ADR-0036](../adr/0036-client-integration-and-account-mapping.md)
§6): the old ledger stays authoritative; rollback is a client flag flip.

## The two halves

**Client side (the client's own repository).** Behind a **feature flag**, after a
successful old-ledger posting the client enqueues a ledger intent and the worker
posts it to Mezgeb — the same intent table, worker and legacy-id idempotency key
from the [client integration spec](client-integration.md). It is asynchronous:
the user's request completes on the old-ledger write alone, so **Mezgeb being
down or slow has zero effect on the user path**, and the backlog drains when
Mezgeb recovers. The client's integration tests cover those two properties.

**Mezgeb side (this repository).** The idempotent `POST /v1/operations` and the
event cursor the client already uses, plus the nightly **comparison job**.

## The comparison job

`mezgeb-cli shadow-compare` compares the ledgers as of a **settled cutoff** and
classifies every difference. See the [runbook](../runbooks/shadow-mode.md) for
the command, the `--legacy` report shape, and triage. In short:

- It reads the old ledger's per-account balances and posting counts and its fee
  total as of a cutoff `T`, and reads Mezgeb **as of the same `T`**
  (`totals_at`, `line_count_at`, `fee_revenue` over `[0, T)`).
- Choosing `T` far enough back that the shadow backlog has drained is the
  **comparison window** — it keeps ordinary asynchronous lag from looking like a
  discrepancy. Past a settled cutoff the two should be identical.
- Each account is `match`, `balance`, `count`, `missing_in_new` or
  `only_in_new`; plus a `fee_total` check. The job exits non-zero on any
  discrepancy.

## The discrepancy dashboard

The job writes `mezgeb_shadow_*` gauges to a Prometheus textfile; the Grafana
dashboard `observability/dashboards/mezgeb-shadow.json` and two alert rules (a
discrepancy fired, the comparison gone stale) read them — the same stack as
[3.09](../roadmap/phase-3-scale-and-integration/09-observability.md). A healthy
shadow shows every panel at zero.

## Acceptance and exit gate

Acceptance is **shadow mode enabled in production**; the exit gate is **the first
7 days with every discrepancy triaged** (step [3.16](../roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md)).
Both need the live environment; the pipeline and comparison are built and tested
here (`crates/cli/tests/shadow_cli.rs`), on the same reference/staging footing as
the other phase-3 production runs.
