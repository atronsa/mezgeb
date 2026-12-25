# Evidence

[Documentation](../README.md) · [Roadmap](../roadmap/README.md)

Proof that each roadmap step's exit gate was met: test results, measurements,
reviews and explanations. A step is marked *Done* in the
[schedule](../roadmap/README.md) only when its evidence file is here.

Files are named `<step>-<topic>.md`, for example
`1.01-accounting-foundations.md`.

| Step | Evidence | Result |
|---|---|---|
| 1.01 | [Accounting foundations](1.01-accounting-foundations.md) | Passed; accounting review pending |
| 1.02 | [Architecture decisions](1.02-architecture-decisions.md) | Passed |
| 1.03 | [Invariants, threat model and regulation](1.03-invariants-threat-model-and-regulation.md) | Passed; regulatory answers pending |
| 1.04 | [Money, currency and identifier types](1.04-money-and-identifier-types.md) | Passed |
| 1.05 | [Chart of accounts and account model](1.05-chart-of-accounts.md) | Passed; accounting review pending |
| 1.06 | [Journal entries and posting rules](1.06-journal-entries-and-posting-rules.md) | Passed |
| 1.07 | [Reference ledger (the oracle)](1.07-reference-ledger-oracle.md) | Passed |
| 1.08 | [PostgreSQL schema v1](1.08-postgresql-schema.md) | Passed |
| 1.09 | [Atomic posting](1.09-atomic-posting.md) | Passed |
| 1.10 | [Concurrency control](1.10-concurrency-control.md) | Passed |
| 1.11 | [Idempotency](1.11-idempotency.md) | Passed |
| 1.12 | [Reversals and adjustments](1.12-reversals-and-adjustments.md) | Passed |
| 1.13 | [Balance verification](1.13-balance-verification.md) | Passed |
| 1.14 | [Holds and two-phase operations](1.14-holds-and-two-phase-operations.md) | Passed |
| 1.15 | [Failure injection and crash recovery](1.15-failure-injection-and-crash-recovery.md) | Passed |
| 1.16 | [Phase 1 exit review and baseline benchmark](1.16-phase-1-exit-review.md) | Passed; Phase 1 gate met |
| 2.01 | [Posting templates](2.01-posting-templates.md) | Passed |
| 2.02 | [Deposits, withdrawals, clearing and suspense](2.02-deposits-withdrawals-and-clearing.md) | Passed |
| 2.03 | [Transfers, merchant payments and fees](2.03-transfers-payments-and-fees.md) | Passed |
| 2.04 | [Refunds and disputes](2.04-refunds-and-disputes.md) | Passed; dispute policy review pending |
| 2.05 | [Accounting periods and closing](2.05-accounting-periods-and-closing.md) | Passed |
| 2.06 | [REST API design](2.06-rest-api-design.md) | Passed; contract review pending |
| 2.07 | [REST API implementation](2.07-rest-api-implementation.md) | Passed |
| 2.08 | [Authentication, authorization and privilege separation](2.08-authentication-and-authorization.md) | Passed |
| 2.09 | [Audit logging and tamper evidence](2.09-audit-logging-and-tamper-evidence.md) | Passed; chain head bottleneck recorded for 3.03 |
| 2.10 | [Offline protocol design](2.10-offline-protocol-design.md) | Passed; external security review requested, card chip confirmation pending |
| 2.11 | [Device registry and voucher issuance](2.11-device-registry-and-vouchers.md) | Passed; tier C only until attestation is verified; firmware handover pending |
| 2.12 | [Receipt ingestion and settlement](2.12-receipt-ingestion-and-settlement.md) | Passed |
| 2.13 | [Gaps, conflicts, expiry, rejections and disputes](2.13-offline-conflicts-and-expiry.md) | Passed; late receipts follow ADR-0019's loss policy, not suspense |
| 2.14 | [Offline deterministic simulation](2.14-offline-simulation.md) | Accepted (2026-12-01); planted bugs caught, seeds reproduce across machines, 14 consecutive clean nightly runs (2026-11-18 to 2026-12-01) |
| 2.15 | [Reconciliation (internal, external, offline)](2.15-reconciliation.md) | Passed; every planted break found, zero false matches, a million items in under two minutes |
| 2.16 | [Phase 2 security review and exit](2.16-phase-2-security-review-and-exit.md) | Review passed and Phase 2 gate met: no open high or critical finding, every abuse case passes, 2.14's 14 clean nights in (2026-12-01); tagged `v0.2.0-functional` (M2) |
| 3.03 | [Hot accounts and contention](3.03-hot-accounts-and-contention.md) | Engineering in progress (step not yet Done): group commit shipped off by default, account-sharding scaffolding complete behind shard-count=1; §7 Zipf acceptance, the gated INV-8 floor and choice of N, and the T1 reference-hardware run pending |
| 3.05 | [Reporting and financial statements](3.05-reporting-and-financial-statements.md) | Passed (engineering); reports reconcile to the trial balance to the santim; §5 reports-under-load validated on the dev box; reference-hardware §5 run and accounting-review exit gate pending |
| 3.06 | [Transactional outbox and event integration](3.06-transactional-outbox.md) | Passed (engineering); outbox written under the chain-head lock so the cursor cannot lose an event; §7 zero-loss harness validated on the dev box; broker-decision exit gate met (ADR-0026); reference-hardware 1M-event run pending |
| 3.07 | [Merchant settlement automation](3.07-merchant-settlement.md) | Passed; a 30-day simulated run reconciles exactly (assets = liabilities to the santim); one payout per (merchant, cycle); the settlement runbook is written |
| 3.08 | [Multi-currency, multi-tenant and ISO 20022 evaluation](3.08-multi-currency-multi-tenant-iso20022.md) | Passed (engineering); ADRs 0028–0030 defer FX, multi-tenancy and ISO 20022 with explicit build-when triggers; guard tests pin ETB as the only enabled currency and prove per-currency balancing; ADRs proposed, pending review |
| 3.09 | [Observability: logs, metrics, dashboards, alerts](3.09-observability.md) | Passed (engineering); hand-rolled `/metrics` with financial (scrape-time SQL) and technical (RED/USE) metrics, Grafana dashboard + alert rules (each with a runbook link), and a no-PII log-scan test; staging alert-firing and the stalled-worker exit-gate drill parked on the staging stack |
| 3.10 | [Backups, point-in-time recovery and disaster recovery](3.10-backups-and-disaster-recovery.md) | Built (engineering); pgBackRest encrypted off-site config + continuous WAL archiving, a restore-to-timestamp script that proves the result with `verify --full` and `verify --chain`, a monthly drill job and the DR runbook (ADR-0032, cold PITR; hot standby deferred); timed drills + recovery tests parked on the staging stack |
| 3.13 | [Client integration design and account mapping](3.13-client-integration-design.md) | Passed (design); a strangler cutover via a client-side intent table, idempotency keyed on the legacy transaction id, and Mezgeb's event cursor for confirmation (ADR-0036); every distinct legacy type and account in the anonymised production extract is mapped, enforced by a bidirectional CI scan (zero unmapped); two gaps recorded with resolutions; the human review of the extract and OQ-2's resolution are the pending exit-gate items |
| 3.14 | [Historical replay and migration verification](3.14-historical-replay.md) | Passed (engineering); `mezgeb-cli import` replays a legacy snapshot through the mapped templates, keyed on the legacy id with the original time as the event time (ADR-0037); the sample reconciles (4 matched, 4 explained, 0 unexplained; fee total matches), history that breaks INV-8 is recorded and explained not faked, and a second replay is a no-op; the full production-snapshot replay + sign-off is the pending exit gate (reference environment) |
| 3.15 | [Shadow mode implementation](3.15-shadow-mode.md) | Passed (engineering); the shadow write is a client-side async flag over the ADR-0036 intent table (user path never blocks on Mezgeb), and `mezgeb-cli shadow-compare` compares both ledgers as of a settled cutoff — balances, posting counts, fee total — classifying every divergence (ADR-0038), with a discrepancy dashboard + alerts + runbook; the test detects planted balance/count/fee/missing/only-in-new divergences and proves the point-in-time window; production enable + the 7-day triage are the live-environment acceptance/exit gate |
| 4.01 | [Full-system fault injection and recovery game day](4.01-game-day.md) | Plan built (engineering); steady-state hypothesis, blast radius, the eight-failure catalogue with per-failure alert/runbook/pass-criteria, and the follow-up template; DB-crash (F1) and outbox-crash (F2) pass on laptop harnesses; the full run under production-shaped load (failover, disk-full, partition, clock skew, 100k-receipt sync burst) is parked on the staging/reference environment |
| 4.02 | [Security assessment](4.02-security-assessment.md) | Internal assessment complete; no open high/critical; ASVS L2 self-assessment, abuse/threat/fuzz suites and cargo-deny/audit run every change, SECURITY.md disclosure in place; the external review was **not** commissioned, stated plainly per the exit gate |
| 4.03 | [Runbooks, operational documentation and readiness review](4.03-readiness-review.md) | Documentation complete; the emergency-freeze and incident-response runbooks close the two gaps, and the production-readiness checklist is filled item by item (Met / Pending-run / Not-met-with-plan); the tabletop exercise waits on a second operator |
| 4.04 | [Release candidate, cutover plan and open-source release](4.04-release-candidate.md) | Plans + public-release hygiene complete; cutover plan, rollback and go/no-go criteria written, OSS files in place; the `v1.0.0-rc.1` tag and the twice-rehearsed cutover/rollback are gated on the earlier runs, and the flip is a separate criteria-driven decision |
