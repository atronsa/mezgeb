# Observability runbook

[Runbooks](README.md) · Step: [3.09 Observability](../roadmap/phase-3-scale-and-integration/09-observability.md) · Decision: [ADR-0031](../adr/0031-observability-pull-based-prometheus.md)

What each alert means and what to do about it. Every alert rule in
`observability/alerts/mezgeb.rules.yml` links here; the headings below are its
`runbook_url` targets. The dashboard is `observability/dashboards/mezgeb-ledger.json`.

## Metrics at a glance

The service exposes Prometheus text at `GET /metrics` (unauthenticated; reach it
only from the monitoring network). Technical metrics come from the request path;
**financial** metrics are read at scrape time through a read-only connection and
appear only when `MEZGEB_METRICS_DATABASE_URL` is set (a `mezgeb_readonly` DSN).

| Metric | Means |
|---|---|
| `mezgeb_http_requests_total{method,status}` | request rate (RED) |
| `mezgeb_http_request_duration_seconds` | request latency histogram (RED) |
| `mezgeb_postings_total{template}` | entries booked by template (operations route) |
| `mezgeb_db_pool_connections{state}` | pool utilisation (USE) |
| `mezgeb_post_attempts_total`, `mezgeb_post_retries_total{kind}`, `mezgeb_post_gave_up_total` | posting contention |
| `mezgeb_worker_last_progress_timestamp_seconds{worker}` | a periodic worker's last progress |
| `mezgeb_suspense_balance_minor{currency}` | suspense (9010, 9040) |
| `mezgeb_escrow_exposure_minor{currency}` | outstanding offline escrow (2050) |
| `mezgeb_clearing_open_items{code}`, `mezgeb_clearing_oldest_age_seconds{code}` | aged clearing items |
| `mezgeb_offline_disputes_open{reason}` | unresolved disputes |
| `mezgeb_verify_last_clean`, `mezgeb_verify_last_run_age_seconds` | last verification |
| `mezgeb_checkpoint_age_seconds` | newest signed checkpoint |

## Verification dirty

**Alert:** `MezgebVerificationDirty` — the last verification run found a
discrepancy. **This is the most serious alert: treat balances as untrusted
until it is resolved.**

1. Read the run: `mezgeb-cli verify --scope full` (or inspect the latest
   `verification_runs` row and its `findings`).
2. Follow [tamper-evidence.md](tamper-evidence.md) — confirm the hash chains and
   locate the first bad entry.
3. Do not post corrections until the cause is understood. Escalate.

## Verification stale

**Alert:** `MezgebVerificationStale` — no verification run has been recorded in
over a day, or none at all.

1. Check the verifier job/schedule is running.
2. Run `mezgeb-cli verify` manually; confirm a fresh `verification_runs` row
   appears and the metric age drops.
3. If the verifier cannot run, treat it like a stalled worker (below).

## Checkpoint stale

**Alert:** `MezgebCheckpointStale` — no signed checkpoint in over two days.

1. Confirm period close is running ([close-period.md](close-period.md)) — a
   checkpoint is signed at each close.
2. Publish the checkpoint ([tamper-evidence.md](tamper-evidence.md)); confirm a
   new `checkpoints` row and the metric age drops.

## Suspense high

**Alert:** `MezgebSuspenseHigh` — suspense (9010 unidentified funds, 9040
unexplained bank debits) is above threshold for a currency.

1. List the open suspense items ([reconciliation.md](reconciliation.md)).
2. Identify and clear each with the right resolution template; suspense should
   return toward zero.
3. If the balance is legitimate but large, retune the threshold in the alert
   rule.

## Clearing stuck

**Alert:** `MezgebClearingItemsStuck` — an open item in a clearing/suspense
account (`{{ $labels.code }}`) has aged past a week.

1. Find the item: `mezgeb-cli ageing` (or the ageing report) over that code.
2. Resolve it per its kind — a pending withdrawal (2020), a disputed balance
   (2060), clearing in transit (9030). See [reconciliation.md](reconciliation.md)
   and [settlement.md](settlement.md).

## Unresolved conflicts

**Alert:** `MezgebUnresolvedConflicts` — open offline conflict cases await an
operator decision.

1. List open disputes (`offline_disputes` where `status = 'open'`).
2. Decide each (paid or refused) per [offline.md](offline.md); the count returns
   to zero.

## Worker stalled

**Alert:** `MezgebWorkerStalled` — a periodic worker (`{{ $labels.worker }}`)
has not made progress for over ten minutes. Expiry, returns and gap timeouts are
not being processed.

1. Check the service is up and the worker loop is running (logs: `offline tick`,
   `offline tick failed`, `offline tick stopped`).
2. If it is erroring every tick, read the error and fix the cause (often the
   database or the issuer key).
3. Restart the service if the loop has hung; confirm
   `mezgeb_worker_last_progress_timestamp_seconds` advances and the alert clears.

### Exit-gate drill (step 3.09 §10)

To prove detection: in staging, stop the worker (pause the offline tick, or hold
its database lock) and confirm `MezgebWorkerStalled` fires within the agreed
bound (default: ten minutes of no progress plus the `for: 1m`). Record the time
to fire. Restore the worker and confirm the alert clears.

## High error rate

**Alert:** `MezgebHighErrorRate` — over 5% of requests are returning `5xx`.

1. Check the error logs (JSON, `target: "access"` and error lines) for the
   failing route and cause.
2. Check the database pool (`mezgeb_db_pool_connections`) for saturation and the
   database itself for health.
3. If a dependency (database, signing key) is down, follow its runbook; the rate
   falls as it recovers.
