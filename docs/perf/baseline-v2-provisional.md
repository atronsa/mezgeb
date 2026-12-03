# Baseline-v2 (PROVISIONAL) and Bottleneck Evidence (step 3.01)

[Performance targets](targets.md) · [Roadmap 3.01](../roadmap/phase-3-scale-and-integration/01-performance-methodology.md)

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
| Date | 2026-12-03 |
| Hardware | Developer machine, **not reference** |
| Database | PostgreSQL 18.6 (`postgres:18-alpine`), local `compose.yaml` on `localhost:55432`, Docker Desktop (engine 29.9.3), Windows 11 |
| Binary | `cargo build --release -p mezgeb-bench` |
| Workload | `--workload realistic`, mix `payment=60,hold=15,read=15,reversal=10`, 1000 wallets, 1000 merchants, Zipf 1.0, closed loop, 32 workers, 5 s warm-up |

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

## Still pending (official, reference hardware)

- **Official baseline-v2** throughput/latency vs. the [§5 targets](targets.md#5-targets), on pinned reference hardware.
- **The one-hour soak** (no latency drift, flat connections and memory).
- Dashboards for the benchmark runs.
