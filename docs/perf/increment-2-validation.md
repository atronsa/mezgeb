# Increment 2 — Functional Validation (step 3.01)

[Performance targets](targets.md) · [Increment 1 validation](increment-1-validation.md) · [Roadmap 3.01](../roadmap/phase-3-scale-and-integration/01-performance-methodology.md)

> **Functional smoke test, not a performance measurement** — same caveat as
> [increment 1](increment-1-validation.md#increment-1--functional-validation-step-301):
> the figures below only confirm the paths run and the ledger stays correct.
> Performance (baseline-v2, on reference hardware) is measured separately.

Increment 2 adds two operation kinds to the realistic workload: **holds** and
**offline receipt sync**. Each is built and validated against PostgreSQL in
turn.

## Environment

Same as increment 1: PostgreSQL 18.6 (`postgres:18-alpine`) via local
`compose.yaml` on `localhost:55432`, Docker Desktop on Windows 11; release
build; developer machine (not reference hardware).

## Holds — validated 2026-12-03

A `hold` op places a hold on a customer wallet and then either captures it to
the merchant or releases it back. The engine requires the **held (escrow)
account** to be pristine (no prior debits or credits), not already used by
another hold, and of the **same type as the source** account. So each hold
opens its own fresh escrow sub-account under the customer-wallet control
(2010, liability — same type as the payer), which satisfies all three
constraints without changing the chart. Capture-vs-release is split by amount
parity.

Results (every run ends with a full `Scope::Full` verification):

| Scenario | Config | Result |
|---|---|---|
| Default mix with holds | 8 workers, 64 wallets, 50 merchants, Zipf 1.0, mix `payment=60,hold=15,read=15,reversal=10` | **PASS** — 140 payments, 33 holds, 23 reversals, 32 reads; 0 errors; verify clean |
| Hold-heavy | mix `payment=40,hold=50,read=10`, 30 merchants | **PASS** — 62 holds, 57 payments, 12 reads; 0 errors; verify clean |

The hold path — place, capture **and** release, each a distinct posting against
a fresh escrow account — keeps the ledger verifiable even when holds are half
the workload. The escrow/capture/release accounting balances; no stranded
escrow.

## Offline receipt sync — pending

To be built next, reusing `mezgeb-offline` (`Receipt`, `SecretKey`, `Voucher`)
as the sim does: register devices, issue vouchers, sign receipts and
`ingest_receipt`. Validated against PostgreSQL and documented here when done.

## Still separate (later work)

Baseline-v2 performance measurement (throughput/latency vs. targets, on
reference hardware), bottleneck evidence, dashboards and the one-hour soak.
