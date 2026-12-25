# Game-day plan

[Game day](README.md) · Step [4.01](../roadmap/phase-4-finalization/01-game-day.md) · Depends on [3.09](../roadmap/phase-3-scale-and-integration/09-observability.md)–[3.16](../roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md)

Component tests miss the interactions between components: a client retrying
while the ledger restarts, a worker resuming after a failover, a backlog
draining after an outage. This plan breaks the whole system on purpose and
proves it recovers **correctly** — not merely that it comes back up.

## Steady-state hypothesis

Before and after every injection, the system is in steady state, defined by
signals we can measure, not by belief:

- **Liveness:** `/healthz` 200, `/readyz` 200 (DB reachable, schema at head).
- **Correctness:** `mezgeb-cli verify --full` clean (stored balances equal the
  journal) **and** `verify --chain` clean (hash chain intact, matches the last
  signed checkpoint).
- **Durability of acknowledgements:** every request the client was told
  succeeded is in the journal exactly once; every request it was told failed is
  absent; every request whose outcome it never learned is safe to retry
  (idempotency key resolves to one entry — ADR-0008).
- **Flow:** postings are being accepted; the outbox cursor advances; the shadow
  comparison stays within its window.

A failure **recovers** when all four hold again, and the time to get there is
recorded.

## Blast radius

Game day runs on the **staging / reference environment only**, never against a
real client's money. Load is synthetic (the chaos loader / `mezgeb-bench`),
isolated to the staging database. Each injection has an explicit stop condition
and an abort (restore the component, then follow the matching runbook). The
shadow comparison keeps running throughout, as in production.

## What to measure, every failure

For each failure, record: **detection time** (injection → alert fired),
**recovery time** (injection → steady state restored), and the five pass checks:

1. `verify --full` and `verify --chain` are clean after recovery.
2. No acknowledged request was lost.
3. No request was applied twice (no duplicate entries for an idempotency key).
4. The expected **alert fired** (and resolved) — the same alert a 3 a.m.
   operator would get ([observability runbook](../runbooks/observability.md)).
5. The **runbook worked**: recovery was possible by following the named runbook
   alone, and any gap in it is a follow-up.

## Failure catalogue

Each row: the fault, how it is injected, the alert that must fire, the runbook
that must suffice, and where it can run. "Laptop" failures are rehearsable now
with the existing harnesses; "staging" failures need the reference environment
(and, for failover, the deferred standby — ADR-0032 §6).

| # | Failure | Injection | Expected alert | Runbook | Where |
|---|---|---|---|---|---|
| F1 | **Database crash under load** | `docker compose kill -s SIGKILL postgres` mid-load; crash recovery from WAL on restart | readiness / scrape-down, posting-error rate | [disaster-recovery](../runbooks/disaster-recovery.md) (restart path) | laptop (`scripts/chaos.sh`) |
| F2 | **Outbox / worker crash** | kill the worker mid-stream; restart; backlog drains | worker-heartbeat stalled, outbox-lag | [observability](../runbooks/observability.md) | laptop (`scripts/chaos-api.sh`) |
| F3 | **Database failover** | promote the standby (or, cold, restore + repoint) and restart the service against the new primary | readiness, DB-unreachable | [disaster-recovery](../runbooks/disaster-recovery.md) | staging |
| F4 | **Disk full on the primary** | fill the data volume to the archiving/WAL limit, then reclaim | archive-lag / checkpoint-age, disk alarm | [disaster-recovery](../runbooks/disaster-recovery.md), [maintain-partitions](../runbooks/maintain-partitions.md) | staging |
| F5 | **Network partition, client ↔ ledger** | drop traffic between the load generator and the proxy for a window | posting throughput → 0, client-side retries | [deploy](../runbooks/deploy.md) (proxy), client retry behaviour | staging |
| F6 | **Clock skew** | skew the host clock forward/back within and beyond tolerance | token-expiry / offline voucher-expiry anomalies | [offline](../runbooks/offline.md), [observability](../runbooks/observability.md) | staging (laptop for the offline-tick portion) |
| F7 | **Mass offline sync burst** | ingest **100k receipts in 10 minutes** after a simulated regional outage | ingestion-lag, offline settlement backlog | [offline](../runbooks/offline.md), [reconciliation](../runbooks/reconciliation.md) | staging |
| F8 | **Emergency freeze and thaw** | stop all postings mid-load, confirm the ledger is quiescent and consistent, then resume | posting throughput → 0 (expected), freeze acknowledged | [emergency-freeze](../runbooks/emergency-freeze.md) | laptop + staging |

### F7 target

The mass sync burst must **ingest correctly within the target**: 100k receipts
in 10 minutes, every receipt either settled or explained (duplicate, expired,
disputed), `verify` clean, and the offline escrow reconciling
([reconciliation runbook](../runbooks/reconciliation.md)). This is the single
hardest steady-state to restore and is the reason F7 is its own line.

## Running it

1. Bring up staging at the pinned reference size, with the shadow comparison and
   all alerts live ([aws-reference-env runbook](../runbooks/aws-reference-env.md)).
2. Establish steady state (the four signals above) under production-shaped load.
3. For each failure F1–F8, in order: start load, inject, watch for the alert,
   recover by the runbook, then confirm steady state and record the row.
4. File a **follow-up** for every gap — a missing alert, a slow recovery, a
   runbook step that did not work, or any dirty check.

## Follow-up issue template

```
Title: [game-day Fn] <one-line symptom>
Failure: Fn — <name>
Observed: <what actually happened: detection s, recovery s, which check failed>
Expected: <the pass criterion that was not met>
Root cause: <model / mapping / timing / config / runbook gap>
Severity: critical | high | medium | low
Fix / accept: <the change, or the written risk acceptance>
Regression test: <the test that now covers it>
```

## Exit gate

No open **critical** follow-ups. Every other follow-up is fixed or explicitly
accepted in writing, and the game-day report
([`docs/evidence/4.01-game-day.md`](../evidence/4.01-game-day.md)) records every
failure's detection time, recovery time and five checks.
