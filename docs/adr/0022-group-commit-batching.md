# 0022. Postings commit in batches: one chain-head lock and one flush amortised over many entries

[All ADRs](README.md)

| | |
|---|---|
| Status | Accepted |
| Date | 2026-12-11 |
| Answers | [ADR-0018](0018-tamper-evidence.md) (the hash chain's single head); [ADR-0012](0012-stored-running-balances.md) (INV-6 `balance_after`); Roadmap [3.03](../roadmap/phase-3-scale-and-integration/03-hot-accounts-and-contention.md); INV-11, INV-12, INV-26 |
| Implemented in | 3.03 — `post_batch` (engine primitive) + before/after [measurement](../perf/3.03-group-commit-measurement.md) + the live API coordinator (`crates/api/src/batch.rs`, `MEZGEB_BATCH_MAX`, **off by default** pending the redesign below); absolute T1 acceptance on reference hardware still to come |

> **Update (2026-12-12): group commit is the wrong lever for the Zipf workload.**
> The coordinator was built first as a *single* committer (a throughput
> regression: one writer forfeits the parallelism the pooled path and Postgres's
> own WAL group commit already give), then redesigned as a **pool of concurrent
> committers**. The redesign is correct and deadlock-free — it surfaced and fixed
> a real bug (a batch holds its account locks to commit in per-entry order, so
> overlapping concurrent batches deadlocked; `post_batch` now locks the batch's
> whole account set ascending up front, ADR-0007). **But under the hot-account
> Zipf workload the acceptance names it still does not win (~0.6×, reproducible):
> a batch must hold the hot merchant's row for the whole batch, so batching
> *amplifies* the hot-account hold time.** Group commit relieves the chain head,
> but under Zipf the hot account row — not the chain head — is the binding
> constraint. So the coordinator ships **off by default**, and the real Zipf fix
> is account-focused (this ADR's Alternatives: shard the hot accounts, or defer
> application for credit-only accounts), which is the next increment's ADR-level
> decision. Evidence: [the measurement](../perf/3.03-group-commit-measurement.md).
> The mechanism below (group commit, deferred appends, invariants) is sound and
> correct; it simply is not the bottleneck under Zipf.

## Context

Step 3.01 identified the write ceiling with evidence
([baseline-v2](../perf/baseline-v2-provisional.md) §"Bottleneck evidence"), and
the 3.02 soaks reconfirmed it: **every posting serialises on one row.** The last
step of a posting is, inside its own transaction,
`SELECT position, hash FROM chain_heads WHERE chain = 'entries' FOR UPDATE`, then
hash, sign, move the head, and `COMMIT` (ADR-0018, `post.rs` step 6). Because the
chain head is a single row and chain order is commit order (INV-11), **all
postings serialise through it**, and each pays its own disk flush at commit.

The numbers are unambiguous:

- Under load the `chain_heads … FOR UPDATE` wait rises from ~10 ms to 160–295 ms
  at the knee and ~500 ms at saturation, while every `INSERT` stays sub-7 ms. The
  time is spent *waiting for the row*, not doing work.
- `pg_stat_activity` shows most active backends blocked on `Lock/tuple` or
  `Lock/transactionid` (another transaction committing); IO is negligible.
- Reads touch neither the chain head nor the account locks and stay ~10 ms p99 at
  any load — so the ceiling is the **write path's locks**, not the server.

A secondary ceiling is the hot **merchant** account rows under Zipf (the
`accounts … FOR UPDATE` wait). It is real but smaller, and workload-shaped; the
chain head is paid by *every* posting regardless of workload.

The design already holds the chain head only from step 6 to commit, so there is
no slack left to trim *within* a single posting. The only way past the ceiling is
to stop paying the lock-and-flush **once per entry**.

## Decision

**Commit postings in batches (group commit).** A batching committer collects the
postings that are ready at the same moment — up to a bounded size, or a short
time window, whichever comes first — and runs them in **one transaction**:

1. For each posting, in committer order, run the posting work *up to but not
   including the chain link* (`post_body`: period lock, account locks, validate,
   insert the entry, update account totals, insert the lines) inside its **own
   `SAVEPOINT`**. The chain append is deliberately *not* done here.
2. Once every entry is written, lock the chain head **once** and append all the
   surviving entries' links in committer order, so the batch extends the single
   chain by N links in order. **Deferring the appends to the end is what makes the
   batch a win**: it holds the chain head only for the appends and the commit. An
   earlier cut that appended inside each entry's savepoint held the head for the
   whole batch's posting work, so concurrent batches blocked on it and throughput
   *collapsed to below solo* — see the measurement.
3. **One `COMMIT`** — one disk flush — makes all surviving entries durable.

Each caller still submits one posting and awaits one result (its `PostedEntry`
with its receipt). A posting that fails its own validation (insufficient balance,
a reused idempotency key, a closed period, a `Busy` lock wait) **rolls back to its
savepoint and returns that error to its own caller**; the rest of the batch is
unaffected and commits. A caller cannot tell a batched commit from a solo one
except by its latency.

The chain head is taken **once per batch** instead of once per entry, and the
fsync is paid **once per batch**. Throughput past the ceiling scales with batch
size until the next bottleneck (hot-account locks, or flush bandwidth) takes over.

### Why this is safe for the invariants

- **INV-11 (single linear chain; chain order = commit order).** The chain stays
  one chain with one head. A batch extends it by N links in the committer's
  order, and they all become durable at the one commit — so chain order is still
  commit order. No second chain, no merge, no reconciliation.
- **INV-26 (per-entry receipts).** Each entry is still hashed and signed
  individually at its own position; its receipt is unchanged.
- **INV-6 (`balance_after`).** Each entry still locks its accounts, updates the
  totals and records `debits_after`/`credits_after` per line exactly as today —
  the batch changes *when* the group becomes durable, not how any one entry's
  running balance is computed. The 3.02 reads that depend on `balance_after` are
  untouched.
- **INV-12 (`recorded_time` monotonic with the sequence).** Within a batch the
  entries are inserted in committer order, so their `sequence`, `recorded_time`
  and chain position all advance together — *tighter* than today, where the three
  are assigned before the chain lock. Across batches the existing "measured, not
  guaranteed" position is unchanged.
- **INV-13 (idempotency).** `claim_key` still runs inside the transaction, per
  entry, before the work — a duplicate in or across batches is still caught.

### Why the verifier, reports and trial balance need no change

Batching does **not** shard any account. Every account is still one row with one
running total, so the trial balance, the reports and the chain verifier see
exactly the same data model they do today. The roadmap's §4 "update the verifier
and reports to understand sharded accounts" and §5 "the trial balance is
unchanged by sharding" are satisfied *because there is no sharding* — a decisive
simplicity win over the account-sharding and multi-chain alternatives.

## Numbers, and how they will be shown

Expected, per the evidence above:

- The global `chain_heads … FOR UPDATE` acquisition count drops by the batch
  factor (one per batch, not one per entry).
- The commit flush count drops by the same factor.
- Projected throughput ≈ (today's single-chain rate) × (effective batch size),
  until the hot **account** locks or the flush bandwidth become the ceiling —
  i.e. this lifts the chain-head ceiling and *then hands off* to the secondary
  (Zipf account) contention, which is a later, smaller problem.

**Measured** as a before/after on the §5 benchmark (realistic Zipf workload): the
same closed-loop capacity and open-loop knee the baseline recorded, with and
without batching, on the dev box — a **relative** improvement and a correctness
check (all invariant, concurrency and simulator tests still green; verify clean).
The **absolute** acceptance criterion (T1 = 200 ops/s under Zipf) needs the pinned
reference hardware that 3.01's acceptance runs are already parked on, so it is
deferred with them; this ADR does not claim it.

**Result** ([3.03 measurement](../perf/3.03-group-commit-measurement.md)): on the
dev box, 16 concurrent workers, payment-only, a modest batch (8–16) gives
**~1.6–1.7× the solo entries/s**; larger batches (32+) regress as the per-batch
account-lock hold time dominates. The chain-head ceiling lifts and *hands off* to
the secondary account contention, exactly as projected above. Correctness held
throughout (batch, posting, periods and refund suites green; verify clean).

## Alternatives considered

- **Shard hot sub-accounts (`fee_revenue:0..N`), summed for reporting.** Attacks
  the *secondary* ceiling (hot account rows), not the global chain head that every
  posting pays. This workload's payment is debit-wallet / credit-merchant with no
  fee account in every entry, and merchants are real external entities that are
  awkward to shard. It would also force verifier, report and trial-balance changes
  (§4, §5). Rejected as neither minimal nor aimed at the dominant bottleneck.
- **Deferred application for credit-only accounts** (append lines now, roll up
  totals asynchronously). Conflicts head-on with INV-6 `balance_after`, which
  3.02 just made the backbone of the fast balance and history reads. Adopting it
  now would unwind 3.02. Rejected.
- **Per-partition chains (N heads, merged at checkpoint).** The highest-throughput
  option, but it breaks INV-11's single commit order, needs a merge/checkpoint
  reconciliation, and forces a verifier and receipt rework — the "Very High" core
  of this step. Kept in reserve: if group commit lifts the ceiling enough, this
  larger hammer is not needed; the exit gate is satisfied either way with numbers.

## Consequences

**Positive:**

- The global chain-head lock and the fsync are amortised over a batch, lifting the
  one ceiling every posting pays.
- The chain stays single and linear: INV-11, INV-26, INV-6, INV-12 and INV-13 all
  hold, and the verifier, reports and trial balance need **no change**.
- 3.02's index-only balance and history reads are untouched.
- Reversible and tunable: batch size and window are knobs; a batch of one is
  today's behaviour, so the change can be rolled toward on live traffic.

**Negative:**

- The batching committer is new machinery and a new failure surface: it must fail
  each member cleanly (savepoint rollback → that caller's error) and must never
  let one posting's panic or lock wait sink the batch.
- Account locks for every posting in a batch are held for the whole batch
  transaction, so hot-account (Zipf) contention *rises* with batch size — the
  batch size and window must be bounded so this secondary cost stays below the
  chain-head saving.
- Per-operation latency gains a floor of up to one batch window; the window must
  be small enough that latency targets (T2, T3) still have headroom.
- The next ceiling (hot merchant rows, or flush bandwidth) surfaces after this,
  and may itself need one of the reserved options later.
