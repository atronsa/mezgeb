# Baseline-v2 (PROVISIONAL) and Bottleneck Evidence (step 3.01)

[Performance targets](targets.md) · [Roadmap 3.01](../roadmap/phase-3-scale-and-integration/01-performance-methodology.md) · [Acceptance status](3.01-acceptance-status.md)

> For the phase-level view — which 3.01 requirements are *engineering-ready*
> versus *acceptance-complete*, and what is left to run — see
> [3.01 acceptance status](3.01-acceptance-status.md). This page is only the
> bottleneck evidence and provisional numbers that feed it.

> ## ⚠️ PROVISIONAL — not an official capacity measurement
> These numbers were taken on a **developer machine** (Docker Desktop), **not**
> the pinned reference hardware ([targets §6](targets.md#6-reference-hardware)).
> They must **not** be cited as the ledger's capacity or compared against the
> targets in [§5](targets.md#5-targets). Their only purpose is to **identify the
> bottleneck with evidence** — the step 3.01 exit gate — on whatever hardware is
> to hand. The **official baseline-v2 and the one-hour soak remain pending**
> reference hardware.

## Environment

| | |
|---|---|
| Date | 2026-12-03 (closed-loop capacity + bottleneck evidence); 2026-12-10 (open-loop latency sweep) |
| Hardware | Developer machine, **not reference** |
| Database | PostgreSQL 18.6 (`postgres:18-alpine`), local `compose.yaml` on `localhost:55432`, Docker Desktop (engine 29.x), Windows 11, `shared_buffers=128MB`, `max_connections=100` |
| Binary | `cargo build --release -p mezgeb-bench` |
| Workload | `--workload realistic`, mix `payment=60,hold=15,read=15,reversal=10`, 1000 wallets, 1000 merchants, Zipf 1.0, 5 s warm-up. Closed loop (capacity): 32 workers. Open loop (latency sweep): 40 workers, `--rate` 10–75, 15 s measured, 2 runs each |

## Provisional throughput and latency

Capacity run, 3× 15 s measured (closed loop, 32 workers):

| Run | Ops/s | payment p99 | read p99 | Busy | deadlock retries | verify |
|---|---:|---:|---:|---:|---:|---|
| 1 | 93 | 3.8 s | 8.5 ms | 5 | 0 | **clean** |
| 2 | 79 | 3.8 s | 9.1 ms | 7 | 0 | **clean** |
| 3 | 62 | 4.8 s | 17.6 ms | 18 | 0 | **clean** |

Overall: **~78 ops/s mean, spread 39%** (degrading run-to-run — unstable on this
shared dev box; this is *why* it is provisional, not a capacity number).

Per kind (mean of the 3 runs):

| Kind | Ops/s | p50 | p99 | p99.9 |
|---|---:|---:|---:|---:|
| payment | 46 | 95 ms | 4159 ms | 4891 ms |
| hold | 12 | 242 ms | 3481 ms | 4373 ms |
| reversal | 9 | 127 ms | 1826 ms | 2419 ms |
| read | 12 | 2.7 ms | 11.7 ms | 18.2 ms |

Note the shape: **writes queue (p99 in seconds), reads are instant (p99 ~10 ms)**.
That is the signature of write-path lock serialization, not resource exhaustion.

## Correctness under load

- **Verification clean** on every run (`Scope::Full`).
- **0 errors** other than `Busy`; `Busy` 5–18 per run (postings that waited out
  the lock timeout — the engine's designed answer to contention).
- **0 deadlock retries** — the engine's ordered row locks (ADR-0007) hold.

## Bottleneck evidence (the 3.01 exit gate)

Two independent sources agree the system is **lock-bound on a few hot rows**, not
CPU- or IO-bound.

**1. `pg_stat_statements` — time is spent waiting inside two statements:**

| Statement | Mean time each | Calls |
|---|---:|---:|
| `SELECT … FROM accounts … ` (the posting's account lock/read) | **170–194 ms** | ~1000–1400 |
| `SELECT position, hash FROM chain_heads WHERE chain = $1 FOR UPDATE` | **118–188 ms** | ~1000–1400 |

Every other statement (the `INSERT`s into `journal_lines`, `journal_entries`,
`entry_chain`, the `UPDATE accounts`, the `UPDATE chain_heads`) is **sub-2 ms**.
The time is not in doing the work; it is in **waiting to acquire the row**.

**2. `pg_stat_activity` wait events, sampled during a run** (5 samples):

| wait_event_type | wait_event | active waiters (range) |
|---|---|---:|
| Lock | `tuple` | 3 – 23 |
| Lock | `transactionid` | 2 – 6 |
| IO | `WalSync` | 0 – 1 |

At any instant most active connections are blocked on a **row lock** (`tuple`) or
on **another transaction committing** (`transactionid`); IO is negligible.

### Conclusion

The dominant bottleneck is **serialization on a small number of hot rows**:

1. **The global hash-chain head.** Every posting takes `SELECT … FROM chain_heads
   … FOR UPDATE` on the **single** chain-head row, so all postings serialize
   through it. This is inherent to the append-only audit chain (a correctness
   feature) and is the system-wide write ceiling.
2. **Hot merchant account rows.** Under Zipf, the popular merchants' account rows
   are locked (`FOR UPDATE`) by many workers at once — the `Lock/tuple` waits and
   the slow `accounts` SELECT.

Reads do not touch either lock and stay at ~10 ms p99 regardless of load,
confirming the ceiling is on the **write path's locks**, not the server.

This is the evidence the exit gate asks for, and it hands the next two steps
their starting point:
- **3.02 (indexing and query optimisation)** — confirm the `accounts` and
  `chain_heads` lookups are index-driven, not scanning, and trim the locked
  critical section.
- **3.03 (hot accounts and contention)** — the hot chain head and hot merchant
  rows are exactly its subject; options include chain sharding/batching and
  reducing time held under the account lock.

## Provisional latency vs targets — open-loop sweep (2026-12-10)

The 2026-12-03 run above was **closed loop**: it finds the throughput ceiling,
but its latencies are those of a saturated system and understate what a client
arriving at its own pace would see (coordinated omission). The
[targets method](targets.md#7-how-the-targets-are-measured-method) therefore
calls for **open loop** (`--rate`) to judge the latency targets T2, T3 and T5,
measuring each operation from when it was *due*. This sweep adds that view.

Offered rates straddle this box's sustainable band (so the curve shows clean
sub-capacity latency and the point where it diverges). Per-kind p99 is the mean
of 2 runs at 1000 wallets / 1000 merchants, Zipf 1.0, 40 workers:

| Offered ops/s | payment p50 | payment p99 | payment p99.9 | read p99 | hold p99 | `chain_heads … FOR UPDATE` mean | Busy |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 10 | 55 ms | 110 ms | 116 ms | 25 ms | 246 ms | 0.5–0.7 ms | 0 |
| 15 | 58 ms | 154 ms | 196 ms | 20 ms | 358 ms | 0.8–6.5 ms | 0 |
| 20 | 60 ms | 241 ms | 345 ms | 30 ms | 501 ms | 3.8–12.7 ms | 0 |
| 25 | 194 ms | 4136 ms | 4554 ms | 3068 ms | 5084 ms | 163–295 ms | 0 |
| ~71 (offered 75) | 20221 ms | 35608 ms | 36154 ms | 34935 ms | 34530 ms | 453–509 ms | 62–71 |

**The curve has a sharp knee between 20 and 25 ops/s.** At or below 20 ops/s
latency is flat and bounded (payment p99 sub-250 ms, reads sub-50 ms, zero
Busy); at 25 ops/s every kind diverges into seconds at once. The cause is
visible in the same `pg_stat_statements` column: the single-row
`chain_heads … FOR UPDATE` wait jumps from ~10 ms to 160–295 ms exactly at the
knee and reaches ~500 ms at saturation, while every INSERT stays sub-7 ms
throughout. This is the Dec-03 bottleneck conclusion — serialization on the
global chain-head row — now shown **as a function of offered load**, which is
the stronger form of the evidence.

> ⚠️ These rates are **one-tenth of T1** and must not be read as capacity. The
> dev box's knee (~20 ops/s ≈ 12 payments/s) is a property of this shared,
> `shared_buffers=128MB`, Docker-on-Windows box, **not** the ledger. It is the
> concrete reason the official baseline-v2 needs pinned reference hardware.

### Where we provisionally stand against T1–T5

| Target | Provisional reading on the dev box | Verdict (dev box only) |
|---|---|---|
| **T1** — sustain ≥ 200 ops/s | Knee at ~20 ops/s; backlog "ceiling" ~71 ops/s only with 35 s latency | Far below; **not approachable here** |
| **T2** — payment p99 ≤ 100 ms at T1 | ≤ 100 ms only at ~10 ops/s offered (110 ms, at the line); 154 ms by 15 ops/s | **Not met** near target load |
| **T3** — payment p99.9 ≤ 500 ms at T1 | ≤ 500 ms up to 20 ops/s (345 ms); 4.5 s at 25 ops/s | **Not met** near target load |
| **T5** — read p99 ≤ 50 ms | Read path stays ≤ 50 ms up to 20 ops/s (25–30 ms); inherits write backlog only once the write path saturates | **Read path meets T5** below the knee |

So the **read path already satisfies T5** when the write path is not saturated;
the write-path targets (T1, T2, T3, and T4 by extension) are gated by the
chain-head serialization and cannot be given a real pass/fail on non-reference
hardware — but the dev box sits an order of magnitude below them, consistent
with the ceiling 3.02/3.03 are chartered to lift.

### Notes on running this on a slow box

- **Setup funding timeout.** Funding 1000 wallets serializes every opening
  deposit through the single bank row; the benchmark's "patient" setup
  lock-timeout was 25 s, too short to complete that chain on a cold dev box, so
  runs failed in setup before reaching their window. Raised to 120 s in
  `crates/bench/src/{main,realistic}.rs`; this touches **setup only**, never the
  measured workload.
- **Residual setup flakiness.** Account-opening in setup still uses the default
  (short) lock-timeout and occasionally refuses Busy under the same bank-row
  contention (one 50 ops/s run was lost this way). Not pursued here; it does not
  affect any completed run's numbers. A follow-up could make account-opening in
  setup patient too.

## Still pending (official, reference hardware)

What *tooling* exists and what still needs *running* is tracked, requirement by
requirement, in [3.01 acceptance status](3.01-acceptance-status.md). In short:

- **Official baseline-v2** throughput/latency vs. the [§5 targets](targets.md#5-targets), on pinned reference hardware. Both the closed-loop capacity run and the open-loop latency sweep (above) exist provisionally; the official run re-takes them on reference hardware and pins its spec into [targets §6](targets.md#6-reference-hardware).
- **The one-hour soak** (no latency drift, flat connections and memory). The *harness* now exists — `mezgeb-bench --soak` plus the [soak dashboard](../../tools/soak-dashboard/README.md) and `scripts/soak-sample.sh` — and is self-validated; the acceptance soak at T1 awaits a host that can sustain T1.
- **Dashboards** — **done**: `tools/soak-dashboard/` renders any soak run offline.
