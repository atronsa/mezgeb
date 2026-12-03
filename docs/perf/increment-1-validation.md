# Increment 1 — Functional Validation (step 3.01)

[Performance targets](targets.md) · [Roadmap 3.01](../roadmap/phase-3-scale-and-integration/01-performance-methodology.md)

> **This is a functional smoke test, not a performance measurement.** It
> checks that the realistic workload's database paths execute and that the
> ledger stays correct — nothing here is a throughput or latency *target*
> result. Baseline-v2 performance numbers are measured separately, on pinned
> reference hardware ([targets §6](targets.md#6-reference-hardware)); the
> figures below come from a developer machine and tiny windows and must not be
> cited as performance.

## What was validated

The realistic workload runner (`mezgeb-bench --workload realistic`, increment 1)
exercises three online operation paths against PostgreSQL, and every run ends
with a full ledger verification (`Scope::Full`):

- **Payment** — a customer wallet pays a Zipf-popular merchant.
- **Reversal** — a worker reverses one of its earlier payments.
- **Read** — a balance read of a Zipf-popular merchant.

Goal: confirm the DB execution paths work and that **ledger integrity holds**
(verification clean, no errors other than the engine's designed `Busy`), under
contention and the reversal/correction path — not to measure speed.

## Environment

| | |
|---|---|
| Date | 2026-12-03 |
| Database | PostgreSQL 18.6 (`postgres:18-alpine`), local `compose.yaml` on `localhost:55432`, Docker Desktop (engine 29.9.3) on Windows 11 |
| Roles | `mezgeb_owner` / `mezgeb_app` / `mezgeb_verifier`, auto-created from `db/init` |
| Binary | `cargo build --release -p mezgeb-bench` |
| Hardware | Developer machine — **not** reference hardware; figures are not performance results |

## Bug found and fixed

The first run **failed**, which is the point of running it: all 38 reversals
errored with

```
reason "benchmark" is unknown or not for this kind of entry
```

The reversal built its `Authorization` with an invalid reason code. The engine
validates reason codes against `REASON_CODES` by entry kind; `benchmark` is not
one. Fixed to use `booking_error`, a valid **reversal** reason code
(`crates/bench/src/realistic.rs`). Payments and reads passed and verification
was already clean on that first run; only the reversal path was affected.

## Results after the fix

Every scenario below ran clean: **0 errors, verification clean**, all op kinds
executed. (Throughput/latency shown only to confirm the paths ran; they are not
performance results — see the banner above.)

| # | Scenario | Config | Result |
|---|---|---|---|
| 1 | Baseline mix, closed loop | 8 workers, 64 wallets, 50 merchants, Zipf 1.0, mix `payment=70,read=20,reversal=10` | **PASS** — 76 payments, 14 reversals, 18 reads; verify clean |
| 2 | High contention (hot top merchant) | 16 workers, 10 merchants, Zipf 1.5, closed loop | **PASS** — verify clean; payments serialise on the hot merchant's row (high p99), no errors |
| 3 | Open loop | `--rate 150`, 8 workers, 50 merchants, **3 runs** | **PASS** — all 3 runs verify clean; backlog shows as latency, as open loop should |
| 4 | Reversal-heavy | mix `payment=50,reversal=40,read=10` | **PASS** — 84 payments, 55 reversals, 16 reads; verify clean |

Observations (functional, not targets):
- No `Busy` refusals or deadlock retries surfaced in these short windows; under
  the hot-merchant case the engine serialised postings on the row lock rather
  than timing out. Exploring the `Busy` / retry frontier under sustained load
  belongs to baseline-v2, not here.
- The reversal path, exercised heavily in scenario 4, keeps the ledger
  verifiable — the correction path is sound under load.

## Conclusion

Increment 1's database execution paths (payment, reversal, read) and ledger
integrity are **verified**. One bug was found and fixed. Baseline-v2 performance
measurement (throughput/latency against targets, on reference hardware) and the
one-hour soak remain separate, later work. Next: **increment 2** — holds and
offline receipt sync.
