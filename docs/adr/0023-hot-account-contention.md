# 0023. Hot-account contention: shard write-hot internal aggregate accounts, summed for reporting — not deferred application

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-12 |
| Answers | Roadmap [3.03](../roadmap/phase-3-scale-and-integration/03-hot-accounts-and-contention.md) (§3 options 1 and 2); [ADR-0022](0022-group-commit-batching.md) (group commit, which this follows); [ADR-0012](0012-stored-running-balances.md) (INV-6 `balance_after`); INV-6, INV-8 |
| Implemented in | 3.03, **gated**: not built until the reference-hardware T1 run names the account that binds (see Decision). Mechanics worked out ahead of the build in the [sharding design sketch](../perf/3.03-account-sharding-design.md). |

## Context

[ADR-0022](0022-group-commit-batching.md) added group commit to lift the
**chain-head** write ceiling, and it does so under a uniform workload (1.6–1.7×).
But measured under the **Zipf** workload the acceptance target names, group
commit is a regression (~0.6×): batching makes the *hot account row* worse, not
better, because a batch holds that row's lock for the whole batch
([measurement](../perf/3.03-group-commit-measurement.md)). The chain head was the
global ceiling 3.01 found; the hot **account** is the secondary one, and it is
what binds once the workload is skewed. This ADR is that secondary ceiling —
roadmap §3's options 1 (shard hot accounts) and 2 (deferred application).

Two kinds of account go hot, and they are not the same problem:

- **Internal aggregates the engine writes on nearly every operation.** The
  payment fee-revenue account (`4010`, and `4020`) is credited by *every*
  `merchant_payment` (roadmap §2: "the fee revenue account sits in nearly every
  payment"). It is hot by construction, not by workload skew. It is a `system`
  account — one row — so every payment serialises on it.
- **External balances made hot by Zipf skew.** A popular merchant's balance
  (`2030:merch-*`) is credited by every payment to that merchant. It is hot in
  proportion to how concentrated the traffic is.

One fact governs both options below: **every account carries a non-negative
balance floor by default** — INV-8, `allow_negative` is false unless the chart
sets it, and this chart sets it nowhere. So no account here is "credit-only with
no balance check": fee revenue is debited by refunds, and a merchant balance is
debited by payouts and refunds, and both are floored.

## Decision

**Prefer sharding of write-hot *internal aggregate* accounts, with the floor
enforced on the logical account; reject deferred application; do not shard
external merchant balances. Implement only once a reference-hardware T1 run shows
an account actually binds at the target — the development box cannot tell which
row binds, and the change touches core invariants, so it is not built on
dev-box evidence alone.**

### The shape, when built

A write-hot internal aggregate (fee revenue) becomes **N physical shard accounts
of one logical account**. A posting that credits the logical account credits one
shard, chosen round-robin or by hash, so N postings spread across N rows instead
of contending on one. The logical account's balance is the **sum of its shards**.

- **Reads and reporting sum the shards.** Balance reads, the trial balance, the
  reports and the chain/balance **verifier** treat the N shards as one logical
  account (roadmap §4 "update the verifier and reports to understand sharded
  accounts", §5 "the trial balance is unchanged by sharding"). This is the
  real cost of the option and where the work is.
- **INV-6 (`balance_after`) is unchanged per shard.** Each shard is an ordinary
  account with its own stored running totals, proven against its own lines
  exactly as today (ADR-0012). 3.02's index-only balance and history reads keep
  working per shard; a read of the *logical* balance sums the shards.
- **INV-8 (the floor) moves from the row to the logical account.** The debit path
  (a refund against fee revenue) must not fail just because one shard is low
  while the aggregate is ample. So a debit either routes to a shard that can
  absorb it, or the non-negative check is evaluated against the summed logical
  balance. This is the one genuine semantic change, and it is why sharding is not
  free.
- **Chart.** The hot aggregate is marked shardable in the chart with its shard
  count; sharding is a property of the account, so the engine and reports learn
  it from the chart, not from scattered special-casing.

### Why not the external merchant balance

A merchant balance is floored (INV-8), debited on every payout and refund, and is
a real external party's money that must present as **one** balance for payout. To
shard it, every debit would have to be routed or rebalanced across shards, and
payouts would span shards — much more than the internal-aggregate case, for an
account whose hotness depends on workload skew that only reference hardware can
quantify. Out of scope here; if a specific merchant is shown to bind at T1, it is
a nameable, rare case to handle operationally, not a reason to reshape every
merchant balance.

## Alternatives considered

- **Deferred application for credit-only accounts (roadmap §3 option 2)** —
  append the lines now, roll the account totals up asynchronously, so the hot row
  is never locked on the posting path. **Rejected.** It needs a credit-only
  account with no balance check, and this ledger has none (INV-8 floors every
  account; fee revenue is debited by refunds). More fundamentally it conflicts
  head-on with INV-6 `balance_after`, which 3.02 made the backbone of the fast
  balance and history reads: a line's running balance cannot be stored at post
  time if the total is rolled up later. Adopting it would unwind 3.02. The
  sharding option keeps `balance_after` intact per shard, which is decisive.
- **Shard the external merchant balances too.** Rejected for this step, as above:
  floored, debited on payout, and one party's single payable balance.
- **Do nothing and lean on group commit.** Group commit (ADR-0022) addresses the
  chain head, not the account row, and under Zipf the account row is what binds —
  so this leaves the acceptance workload unaddressed. But note the inverse is also
  true: *on uniform load the chain head binds and the account row does not*, so
  whether any account sharding is needed **at the T1 target on reference
  hardware** is unproven. Hence the gate: the analysis is recorded now; the build
  waits for the T1 run to name the binding account (roadmap §10 — the ADR records
  the decision and the evidence it is waiting on).

## Consequences

**Positive:**

- Attacks the *actual* Zipf ceiling — the hot account row — rather than the chain
  head group commit already covers, and does so for the account the engine itself
  forces into every payment (fee revenue).
- `balance_after` (INV-6) and the per-shard model are untouched; 3.02's reads keep
  working. No async, no eventual consistency, no second write path.
- The logical-account view keeps the trial balance and reports correct by summing
  shards, so the double-entry and verification story is preserved.

**Negative:**

- The verifier, the trial balance, the reports and balance reads all learn the
  logical/physical distinction — real, cross-cutting work (roadmap §4, §5).
- INV-8 becomes a logical-account invariant for sharded accounts, with debit
  routing or an aggregate floor check — the one genuine semantic change, to be
  specified when built.
- A sharded account's rows multiply by N; N is a tuning knob (too small: still
  hot; too large: wasted rows and wider reporting sums).
- Implementation is gated on reference-hardware evidence, so 3.03's acceptance
  stays open until that run exists (parked with 3.01's runs). This ADR does not
  claim the target is met.
