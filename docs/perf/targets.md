# Performance Targets and Workload (step 3.01)

[Roadmap: 3.01 Performance Methodology](../roadmap/phase-3-scale-and-integration/01-performance-methodology.md)

This document sets the performance **targets** the ledger must meet, and the
**realistic workload** the benchmark (`mezgeb-bench`) drives to test them. The
targets are derived from projected volumes; the projections are built from a
small set of **assumptions**. Every assumption that depends on the first
production client is marked **[TBD]** and carries a placeholder so the method
runs now. When the first client's real projections arrive, replace the
placeholders in [§2](#2-projection-assumptions) and the targets in
[§5](#5-targets) follow from the same arithmetic.

> **Status:** the first production client is not yet committed, so every
> client-specific input below is a labelled placeholder, not a commitment. The
> arithmetic linking projections → demand → targets is the deliverable; the
> numbers are provisional.

## 1. Why a realistic workload

Optimising against raw 2-line postings (the 1.16 baseline) optimises the wrong
thing: a real platform mixes online payments, holds, offline receipt syncs and
reads, and its merchants are not uniform — a few popular ones take most of the
traffic and serialise on their own account row. Targets set against a workload
that ignores skew and read load would be met in the benchmark and missed in
production. So the benchmark must reproduce, in shape, what the first client
will actually send.

## 2. Projection assumptions

Each row is an input to the demand arithmetic in [§3](#3-demand). Values are
placeholders pending the first client; **basis** says where the real number
will come from.

| # | Symbol | Assumption | Placeholder [TBD] | Basis (who confirms) |
|---|---|---|---:|---|
| A1 | `U` | Registered accounts, year 1 | 1,000,000 | First client's onboarding projection |
| A2 | `d` | Daily-active share of accounts | 20% | First client's analytics / comparable platform |
| A3 | `w` | Write operations per active account per day | 3 | First client's product mix |
| A4 | `g2` | Year-2 volume multiple over year 1 | ×4 | First client's growth plan |
| A5 | `g3` | Year-3 volume multiple over year 1 | ×10 | First client's growth plan |
| A6 | `P` | Peak-hour share of a day's volume | 12% | Diurnal curve; conservative single busy hour |
| A7 | `r` | Reads per write (balance/statement queries) | 5 | API access patterns of the client app |
| A8 | `f` | Offline share of write volume (voucher receipts) | 15% | Offline adoption in target regions |
| A9 | `s` | Zipf skew of merchant popularity | 1.0 | Merchant long-tail; tune to client's top-merchant share |
| A10 | `M` | Distinct merchants receiving payments | 50,000 | First client's merchant base |

All placeholders are deliberately **round and conservative**. They are not
forecasts; they exist only so the method produces a number today.

## 3. Demand

Write operations per day, year 1:

```
writes/day (Y1) = U × d × w = 1,000,000 × 0.20 × 3 = 600,000
```

Average and peak **write** rate (postings include online payments, holds and
offline receipt settlements — see the mix in §4):

```
avg writes/s (Y1) = 600,000 / 86,400            ≈ 7 /s
peak writes/s (Y1) = 600,000 × P / 3,600
                   = 600,000 × 0.12 / 3,600      ≈ 20 /s
```

Reads add load without posting:

```
peak reads/s (Y1) = peak writes/s × r ≈ 20 × 5  ≈ 100 /s
```

Scaled by the growth multiples:

| Year | Writes/day | Avg writes/s | **Peak writes/s** | Peak reads/s |
|---|---:|---:|---:|---:|
| 1 | 600,000 | ≈ 7 | **≈ 20** | ≈ 100 |
| 2 (×4) | 2,400,000 | ≈ 28 | **≈ 80** | ≈ 400 |
| 3 (×10) | 6,000,000 | ≈ 69 | **≈ 200** | ≈ 1,000 |

> Recompute this table by substituting the real values of A1–A10. The target in
> §5 keys off **year-1 peak writes/s**.

## 4. Workload mix

The benchmark issues operations in these proportions (of **write** volume),
plus reads at ratio `r`. Percentages are [TBD], pending the client's product
mix; placeholders below.

| Operation | Share [TBD] | Engine path | Cost shape |
|---|---:|---|---|
| Online payment (transfer / merchant payment) | 50% | 2–4 line posting, signed receipt | Row locks on payer + payee; payee may be a hot merchant |
| Hold authorise + capture/release | 15% | hold then capture or release | Two round trips; escrow row |
| Offline receipt sync + settlement | 20% | voucher receipt ingest → settle | Batchy, idempotent; chain checks |
| Reads (balance / statement) | ratio `r` | query only | No write lock; index-bound |
| Reversal / refund | 10% | reversing entry | As a posting, against an earlier one |
| Administrative (period ops, adjustments) | 5% | template / raw-line adjustment | Rare; maker-checker |

This table is the **demand model** for real traffic. The benchmark drives the
online subset of it — payment, hold, reversal and read; **offline sync and
admin are not driven by the benchmark** (offline is covered by step 2.14, admin
is rare and maker-checker). The runnable mix defaults to
`payment=60,hold=15,read=15,reversal=10` and is set with `--mix`.

**Merchant skew.** Payees are drawn from `M` merchants by a **Zipf(`s`)**
distribution, so the most popular merchant receives a large, contention-heavy
share while the long tail is nearly uniform. This replaces the baseline's
binary "uniform vs one hot account" with a realistic gradient, and it is what
feeds step 3.03 (hot accounts and contention). `s = 1.0` is the placeholder;
calibrate it so the top merchant's share matches the client's real
concentration.

## 5. Targets

Derived from §3. The headline target follows the roadmap: **sustained
throughput at 10× the year-1 peak**, plus a tail-latency bound.

| # | Target | Value | Derivation |
|---|---|---:|---|
| T1 | Sustained postings/s under the §4 mix | **≥ 200 /s** | 10 × year-1 peak writes/s (20) |
| T2 | p99 latency, online payment, at T1 load | **≤ 100 ms** | Interactive budget; baseline uniform p99 was 41–67 ms |
| T3 | p99.9 latency, online payment, at T1 load | **≤ 500 ms** | Allows for occasional contention |
| T4 | Hottest single merchant sustained | **≥ 150 /s** at p99 ≤ 250 ms | Top-of-Zipf account; refined in 3.03 |
| T5 | Read p99 at peak read load (`r ×` T1) | **≤ 50 ms** | Index-bound queries |
| T6 | Soak stability (1 hour at T1) | No latency drift; flat connections and memory | 3.01 testing requirement |
| T7 | Headroom to year-3 peak (200 /s) | Met by T1 at 1× | T1 already ≥ year-3 peak; confirms 3-year runway |

Notes:
- **T1 ≥ year-3 peak.** Because the growth multiples put year-3 peak at ≈200/s,
  hitting "10× year-1" (also ≈200/s) gives roughly three years of runway at the
  placeholder assumptions. Real client numbers may change this; the relation to
  re-check is `T1 = 10 × peak(Y1)` vs `peak(Y3)`.
- **The constraint is skew, not aggregate.** Baseline v1 already does ~700/s
  uniform but only ~220–300/s on one hot account. T1 (aggregate) looks easy;
  T4 (hot merchant) is the real target and the reason 3.02–3.03 exist.

## 6. Reference hardware

Targets are meaningful only against fixed hardware. **[TBD]** — to be pinned in
the first baseline-v2 run and recorded here (vCPU, RAM, disk class/IOPS,
Postgres version and key `postgresql.conf` settings, client/server colocation).
The 1.16 baseline ran on a GitHub `ubuntu-latest` runner (modest, shared); the
production reference will be stronger, so baseline-v2 numbers are expected to
exceed v1 on the same scenarios.

## 7. How the targets are measured (method)

- **Load model:** open loop (`--rate`) for latency targets, so a backlog shows
  as latency (avoids coordinated omission); closed loop for the raw capacity
  ceiling. Latency is measured from when an operation was **due**.
- **Mix & skew:** `mezgeb-bench --workload realistic` drives a configurable
  operation mix (`--mix`) with Zipf(`s`) merchant selection (`--zipf`,
  `--merchants`) — the realistic workload. The existing uniform/hot scenarios
  are untouched and remain the default, for continuity and regression
  comparison with v1. The benchmark drives the **online** paths — payment,
  hold, reversal and read (increments 1 and 2, validated against PostgreSQL).
  **Offline receipt sync is deferred from the benchmark**: its correctness is
  already covered by [step 2.14](../evidence/2.14-offline-simulation.md), and
  its throughput, if needed, is best measured by extending 2.14's offline
  harness rather than rebuilding the offline subsystem here (see
  [increment-2 validation](increment-2-validation.md#offline-receipt-sync--deferred-from-this-benchmark-decision-2026-12-03)).
- **Reproducibility:** each scenario run `--runs` times; throughput spread
  `(max − min) / mean` must stay **< 10%** (as in v1).
- **Soak:** a 1-hour run at T1 with no latency drift and no growth in
  connections or memory (T6).
- **Baseline v2:** one recorded run of the full mix on reference hardware, with
  `--statements` (top `pg_stat_statements`) and lock-wait evidence, establishes
  where we start against T1–T5.
- **Exit gate (3.01):** the dominant **bottleneck is identified with evidence**
  — `pg_stat_statements` for query time and `pg_locks` / lock-wait time for
  contention — which hands 3.02 (indexing) and 3.03 (hot accounts) their
  starting point.

## 8. Open items (resolve with the first client)

- Replace A1–A10 placeholders with the client's real projections; recompute §3.
- Confirm the §4 mix against the client's product and the API's read patterns.
- Calibrate Zipf `s` and `M` to the client's real top-merchant concentration.
- Pin reference hardware (§6) and re-state T1–T5 if it differs from the
  production target environment.
