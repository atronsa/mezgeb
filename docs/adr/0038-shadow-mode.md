# 0038. Shadow mode: the client shadow-writes each posting to Mezgeb asynchronously behind a feature flag (the user path never blocks on it); a nightly point-in-time comparison classifies every balance/count/fee divergence, surfaced on the observability stack

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-22 |
| Answers | Roadmap [3.15](../roadmap/phase-3-scale-and-integration/15-shadow-mode.md) (all sections); builds on [ADR-0036](0036-client-integration-and-account-mapping.md) (intent table, worker, legacy-id keys), [ADR-0037](0037-historical-replay-and-verification.md) (the backfill the shadow sits on top of), [ADR-0031](0031-observability-pull-based-prometheus.md) (metrics, dashboards, alerts) |
| Implemented in | 3.15: the comparison job `mezgeb-cli shadow-compare` (`crates/cli/src/shadow.rs`), the engine point-in-time count `line_count_at`, the discrepancy dashboard (`observability/dashboards/mezgeb-shadow.json`) + alerts + runbook (`docs/runbooks/shadow-mode.md`), and the end-to-end test (`crates/cli/tests/shadow_cli.rs`). The client-side feature flag, intent enqueue and worker are the client's own repository. Enabling shadow in production and the 7-day triage run on the live/staging environment (the acceptance and exit gate) |

## Context

The backfill (3.14) proved *history* reproduces. Shadow mode is how we prove
*live traffic* does, before Mezgeb carries any weight: "only real traffic reveals
the cases that weren't anticipated" (roadmap 3.15 §2). The old ledger stays
authoritative; Mezgeb runs beside it on the same traffic, and the two are
compared. The hard constraint is that **the shadow must never block or fail the
user path** — a Mezgeb outage must be invisible to users.

The pieces for this already exist from [ADR-0036](0036-client-integration-and-account-mapping.md):
the client-side intent table, the retry worker, and idempotency keyed on the
legacy transaction id. Shadow mode turns them on for live traffic and adds the
comparison.

## Decision

### 1. The shadow write is a client-side flag over the existing intent table

After a successful **old-ledger** posting, and only then, the client — behind a
feature flag it can turn off instantly — enqueues a ledger intent and lets the
worker post it to Mezgeb (ADR-0036). This is asynchronous and out of band: the
user's request completes on the old-ledger write alone. If Mezgeb is down or
slow, intents accumulate and the worker drains them on recovery; the user path is
untouched. Because the enqueue happens only after the old-ledger success, the
shadow can never record something the authoritative ledger did not.

This half lives in the **client's** repository (Mezgeb stays a generic ledger,
ADR-0001/2.01). Mezgeb's side is the idempotent `POST /v1/operations` and the
event cursor it already offers, plus the comparison below. The integration tests
that the user path is unaffected and the backlog drains are the client's, over
that flag and worker; the Mezgeb-side enabler is that shadow posting is
out-of-band and idempotent, which the backfill already exercises.

### 2. A nightly comparison as of a settled cutoff (a comparison window)

`mezgeb-cli shadow-compare` compares the two ledgers **as of a cutoff `T`**:
per-account normal-side balance, posting count, and the fee-revenue total. It
reads the old ledger's figures as of `T` from a report the old ledger produces,
and reads Mezgeb as of the *same* `T` with the engine's point-in-time primitives
(`totals_at`, the new `line_count_at`, `fee_revenue` over `[0, T)`).

Choosing `T` far enough back that the shadow backlog for it has drained is the
**comparison window**: it stops ordinary asynchronous lag from looking like a
discrepancy. Past a settled cutoff the two ledgers should be identical, so any
remaining difference is real.

### 3. Every difference is classified

Each account is `match`, or one of `balance`, `count`, `missing_in_new` (old has
it, Mezgeb has no activity by `T`), `only_in_new` (Mezgeb has activity the old
ledger did not declare); plus a `fee_total` divergence. The job writes a report
and exits non-zero on any discrepancy, so a scheduler pages on the exit code.

### 4. Discrepancies surface on the existing observability stack

The job writes the discrepancy counts to a Prometheus textfile
(`mezgeb_shadow_*` gauges); a Grafana dashboard and two alert rules (a
discrepancy fired, and the comparison going stale) read them, each linking the
shadow runbook — the same pull-based pattern as [ADR-0031](0031-observability-pull-based-prometheus.md).
"Shadow mode enabled in production" is the acceptance; "the first 7 days with
every discrepancy triaged" is the exit gate, both on the live/staging
environment.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Async shadow write + nightly point-in-time comparison (chosen)** | User path never blocks on Mezgeb; a settled window removes lag noise; reuses the intent table, keys and observability already built | Two ledgers run in parallel; a comparison is only as good as the cutoff being settled |
| Synchronous dual-write (post to Mezgeb inside the user request) | Simpler to reason about "both wrote" | Couples the user path to Mezgeb's availability — a Mezgeb blip becomes a user-visible failure, the one thing shadow mode must not do |
| Continuous streaming comparison (reconcile per event live) | Catches divergence sooner | Far more moving parts; conflates lag with divergence unless it tracks the backlog; the nightly settled-window job is enough to triage and is simple to operate |

## Consequences

**Positive:** Live traffic is validated against Mezgeb with zero user risk; the
comparison is a plain, repeatable, read-only job whose results page through the
same dashboards and alerts as everything else. The settled-window rule gives a
clean match-or-divergence verdict. Rolling back is a client flag flip.

**Negative:** The client carries the flag, worker and old-ledger report-export
work (its own repository), and the comparison is trustworthy only if the cutoff
is genuinely settled — the runbook makes checking that the first triage step. The
production enable and 7-day triage need the live environment and are gated there,
like the other phase-3 reference/staging runs.

**Makes out of date:** nothing in the engine beyond the added `line_count_at`.
Adds `mezgeb-cli shadow-compare`, the shadow dashboard, alerts and runbook. Step
[3.16](../roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md)
operates this and resolves the discrepancies to exit Phase 3.
