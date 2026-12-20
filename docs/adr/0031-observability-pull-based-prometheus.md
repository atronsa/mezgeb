# 0031. Observability is pull-based Prometheus text we render ourselves: financial gauges from scrape-time SQL, technical counters from an in-process registry; dashboards and alerts as code

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-20 |
| Answers | Roadmap [3.09](../roadmap/phase-3-scale-and-integration/09-observability.md) (all sections); [ADR-0001](0001-separate-service-own-database.md) (one service, one database); deps [1.13](../roadmap/phase-1-core-engine/13-balance-verification.md) (verification runs, checkpoints), [2.07](../roadmap/phase-2-operations-and-security/07-rest-api-implementation.md) (the REST service), [2.13](../roadmap/phase-2-operations-and-security/13-offline-conflicts-and-expiry.md) (offline conflicts) |
| Implemented in | 3.09, in increments (metrics module + collectors, `/metrics` endpoint + technical metrics, dashboards + alert rules + log-scan test + runbook) |

## Context

A silent failure costs money: a stalled posting worker, suspense creeping up, a
verification that came back dirty, a checkpoint that stopped advancing (roadmap §2).
The objective is to see the ledger's **health** and its **financial integrity** in
real time (§1). Those are two different kinds of signal:

- **Financial integrity** is a set of point-in-time truths about the ledger right
  now — is the last verification clean, how old is the newest checkpoint, what is
  sitting in suspense, how long has a clearing item been open. These are read, not
  counted.
- **Technical health** is the RED/USE picture — request rate, errors and duration;
  utilisation, saturation and errors of the pool and the engine's contention.
  These are counted as traffic flows.

Two facts shape the design. First, this is **one service** ([ADR-0001](0001-separate-service-own-database.md)),
so distributed tracing is not justified (§3); a request id propagated from the
client and logged is enough, and tracing is revisited only if more services
appear. Second, the ledger already keeps what the financial signals need cheaply:
per-account running totals are cached on `accounts` (`debits_total`,
`credits_total`), verification records every run in `verification_runs`
(`result`, `finished_at`), and `checkpoints` records each signed period close
(`at`). So the financial truth is a handful of indexed reads, not a scan of the
journal.

## Decision

### 1. We render Prometheus text ourselves; no metrics library

A small in-crate registry renders the Prometheus text exposition format and serves
it at `GET /metrics`. No `metrics`/exporter dependency is added. This keeps the
dependency set minimal and auditable (the project's ethos), gives full control over
label cardinality, and fits the pull model: a scrape is a request the service
answers from its current state.

### 2. Financial metrics are gauges collected by SQL at scrape time

On each scrape, the handler reads the ledger's current truth — cheap, because it
reads cached totals and small recorded-run tables, and always current, with no
background aggregate to drift:

| Metric | Source | Shape |
|---|---|---|
| `mezgeb_suspense_balance_minor{currency}` | sum of balances of `9010` (suspense) and `9040` (unexplained bank debits) | gauge |
| `mezgeb_clearing_open_items{code}` / `mezgeb_clearing_oldest_age_seconds{code}` | the ageing query over `AGED_ACCOUNTS` (`2020, 2060, 9010, 9030, 9040`) | gauge |
| `mezgeb_escrow_exposure_minor{currency}` | sum of balances of `2050` (offline escrow) | gauge |
| `mezgeb_offline_conflicts_unresolved` | offline devices in `conflict` status | gauge |
| `mezgeb_verify_last_result` / `mezgeb_verify_last_run_age_seconds` | latest `verification_runs` (`result` as `1`=clean/`0`=dirty; age of `finished_at`) | gauge |
| `mezgeb_checkpoint_age_seconds` | `now − max(checkpoints.at)` | gauge |

### 3. Technical metrics are counters and histograms in an in-process registry

Updated as traffic flows, read at scrape:

- **RED** — a request-duration histogram and a request counter, labelled by method
  and a bounded status class (`2xx`/`4xx`/`5xx`), from the existing Axum middleware.
- **USE** — DB pool utilisation and saturation from `PgPool` (`size`, `idle`,
  waiters), and the engine's **retries** and **lock waits** (serialisation
  conflicts and head-lock contention) as counters.
- **Postings by template** — `mezgeb_postings_total{template}`, a counter the API
  increments when a template books an entry. It counts live API traffic; postings
  made out of band (the CLI `settle`/`payout`, offline redemption) are not counted,
  and that is noted where the metric is defined.

### 4. Labels are bounded

Only fixed, low-cardinality label sets: status class, currency, account code, and
template name drawn from the closed `RELEASED` set. Never an account id, client id,
or a path with ids in it. This holds cardinality within Prometheus's limits (§3).

### 5. Logs stay structured JSON, with no PII or secrets

Logging keeps the `tracing` JSON subscriber already in place. The request id a
client sends is propagated and logged. An **automated log-scan test** (§5) asserts
that the fields a handler logs carry no PII and no secret (no authorization header,
token, key, pan, email, or raw request body). No distributed tracing is added.

### 6. Dashboards and alert rules are code

Grafana dashboards live in the repo as JSON (`observability/dashboards/`); Prometheus
alerting rules live as YAML (`observability/alerts/`). **Every alert carries a
runbook link** (§7 acceptance) into `docs/runbooks/`. The alerts are: verify failure
(`mezgeb_verify_last_result == 0`), checkpoint missing/stale
(`mezgeb_checkpoint_age_seconds` over bound), suspense above threshold, a stalled
worker, and error rate (`5xx` ratio).

### 7. The stalled-worker signal

Each periodic job — first the batch `Coordinator` — exports a last-progress
timestamp gauge; `now − last_progress` over the agreed bound fires the stalled-worker
alert. Inducing a stall and seeing the alert fire within the bound is the step's exit
gate (§10).

### What is built now, and what waits

The metrics module, the collectors, the registry, the `/metrics` endpoint, the
dashboards, the alert rules, the log-scan test and the runbook are built now and
unit-tested. **Firing every alert in staging (§5) and the exit-gate stall test**
need a running staging stack (Prometheus, Grafana, Alertmanager) and are parked with
the other Phase-3 reference-environment runs on the AWS chain.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Render Prometheus text ourselves** | No new runtime dependency; full cardinality control; financial metrics are naturally pull gauges | We own the exposition code and must keep it correct (pinned by a format test) |
| `metrics` facade + `metrics-exporter-prometheus` | Idiomatic, less code, tested histograms | A dependency tree to vendor, audit and keep current — rejected for minimal deps |
| Push gateway / StatsD | Works for short-lived jobs | A long-lived service is a natural scrape target; push adds a component and a failure mode |
| Financial metrics as background-aggregated counters | O(1) at scrape | Can drift from the ledger and needs a job; scrape-time SQL over cached totals is already cheap and always current |
| OpenTelemetry distributed tracing | Rich request tracing | Not justified for one service (§3); request ids suffice; revisit when services multiply |

## Consequences

**Positive:** no new runtime dependency; the financial signals are read straight
from the ledger at scrape and cannot drift; cardinality is bounded by construction;
every alert points at a runbook; and the stalled-worker gauge gives the exit-gate
signal directly.

**Negative:** the exposition format is ours to keep correct — a test pins it.
Scrape-time SQL runs on every scrape; it is cheap (cached totals, small tables) but
not free, so the scrape interval is a cost knob. `mezgeb_postings_total` counts only
API traffic.

**Makes out of date:** the API gains a `/metrics` route and a metrics module;
`observability/dashboards/` and `observability/alerts/` appear; an observability
runbook is added; the no-PII logging rule is documented with the subscriber config.
