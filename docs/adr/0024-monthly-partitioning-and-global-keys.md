# 0024. Monthly range partitioning, with global uniqueness held in non-partitioned key tables

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-15 |
| Answers | Roadmap [3.04](../roadmap/phase-3-scale-and-integration/04-partitioning-and-archival.md) (§3, §4); [ADR-0008](0008-idempotency-in-posting-transaction.md) (idempotency in the posting tx); [ADR-0018](0018-tamper-evidence.md) (the hash chain); [ADR-0006](0006-uuidv7-identifiers.md); INV-9, INV-11, INV-12, INV-13, INV-14 |
| Implemented in | 3.04, in increments (DDL + migration test, maintenance job, archival runbook) after this decision |

> **Addendum (2026-12-15), found while implementing: incoming foreign keys, and
> a registry instead of dropping them.** The inventory before the journal
> conversion found **18** foreign keys referencing `journal_entries(id)`, not the
> two this ADR named (`idempotency_records`, `entry_chain`): also `holds` (×2),
> `refund_tallies`, `adjustment_requests`, the offline device/voucher/dispute
> tables (0011–0013), the reconciliation tables (0014), `reversal_claims` (×2),
> and the two self-references `reverses_entry_id` and `refunds_entry_id`. Every
> one breaks when the primary key becomes `(id, recorded_time)`, because a foreign
> key must reference a unique key that contains the partition key. Dropping all 18
> and leaning on the verifier (this ADR's plan for the two it knew about) is too
> much DB-enforced integrity to give up on a ledger. **Decision: add a small
> non-partitioned registry `entry_ids (id UUID PRIMARY KEY)`, written in the
> posting transaction before the entry, and re-point all external foreign keys at
> `entry_ids(id)` instead of `journal_entries(id)`.** `journal_entries.id` itself
> gets a foreign key into the registry (a partitioned table may reference a
> non-partitioned one), so no entry can exist without its registry row. The one
> parent/child key that stays on the partitioned tables is
> `journal_lines (entry_id, recorded_time) → journal_entries (id, recorded_time)`,
> since lines are co-partitioned with their entry. Net effect: **no referential
> integrity is dropped** — it moves to the registry — which is strictly better
> than the two-FK carve-out above, so the verifier's two compensating checks
> (added in #207 for `reversal_claims`) become belt-and-braces rather than the
> only guard. This enlarges the journal conversion (a new table, a posting-path
> write, and re-pointing ~17 FKs across ten migrations), so it is its own
> increment.

## Context

`journal_entries`, `journal_lines` and `audit_events` grow without bound and can
never be trimmed — financial history is kept (roadmap §2). At multi-billion rows,
vacuum, backup and time-ranged queries degrade. The fix is **declarative RANGE
partitioning by month**, so old months become separate relations that vacuum and
back up independently and can be detached to cheaper storage, while time-ranged
reads prune to a few partitions.

Postgres imposes one hard rule that drives the whole design: **every unique
constraint (and primary key) on a partitioned table must contain the partition
key**, and a foreign key into a partitioned table must reference such a key. Our
big tables carry constraints that are deliberately **global**, and a month key
cannot be added to them without destroying what they guarantee:

- `journal_entries` PK `id`; `sequence` UNIQUE (INV-12, posting order); the
  idempotency unique `(client_id, idempotency_key)` (INV-13); `reverses_entry_id`
  UNIQUE (INV-14, reversed at most once).
- `journal_lines` PK `(entry_id, line_no)`, FK `entry_id → journal_entries(id)`.
- `audit_events` PK `position`; its own hash chain by `position`.

Adding the month to `(client_id, idempotency_key)` would let the same client
reuse a key in a different month; adding it to `reverses_entry_id` would let an
entry be reversed once *per month*. Those are not acceptable.

Two facts in the current schema make this tractable:

- **Idempotency already lives in a non-partitioned table.** `idempotency_records`
  (PK `(client_id, idempotency_key)`, ADR-0008) is claimed first in the posting
  transaction and is the real global guard for INV-13; the inline constraint on
  `journal_entries` is a second copy.
- **The hash chain already holds a global entry-id key.** `entry_chain`
  (ADR-0018) has `entry_id UNIQUE` and one row per entry; kept non-partitioned, it
  already guarantees entry ids are globally unique, independently of
  `journal_entries`' own key.

## Decision

**Partition the three big tables by month on a physical timestamp, demote their
internal unique constraints to per-partition, and keep every *global* invariant in
small non-partitioned key tables (one of which already exists).**

### Partition key and layout

- **`journal_entries`** — RANGE by month on `recorded_time` (the insert-time
  `clock_timestamp()`, never null, monotonic enough for month buckets; the
  accounting period, INV-10, stays a separate concept). PK becomes
  `(id, recorded_time)`.
- **`journal_lines`** — carry a copy of the entry's `recorded_time`, partition by
  it (so a line sits in the same month partition as its entry), PK
  `(entry_id, line_no, recorded_time)`, FK `(entry_id, recorded_time) →
  journal_entries (id, recorded_time)`. The parent/child FK survives, within
  aligned partitions.
- **`audit_events`** — RANGE by month on `at`, PK `(position, at)`.

`sequence` stays a single global `GENERATED ALWAYS AS IDENTITY` — the generator,
not the index, is what makes it unique, so its per-partition unique index is only
a local backstop. INV-12 (posting order) is unaffected; reads by `sequence` or by
chain `position` simply span partitions.

### Global uniqueness → non-partitioned key tables

- **INV-13 (idempotency).** Keep `idempotency_records` non-partitioned; it remains
  the global guard. The inline journal_entries idempotency uniques become
  per-partition (or are dropped). The composite FK
  `idempotency_records → journal_entries(id, client_id, idempotency_key)` cannot
  target a partitioned table, so it is **dropped**; the record keeps its
  `entry_id UNIQUE` link, and that the record and entry agree on client and key is
  enforced by the engine at write time (as today) and re-checked by the verifier.
- **INV-14 (reversed at most once).** Add a non-partitioned **`reversal_claims`**
  (`reverses_entry_id UUID PRIMARY KEY`, `entry_id UUID NOT NULL UNIQUE`), claimed
  in the posting transaction exactly as an idempotency key is. It is the global
  guard; the inline `reverses_entry_id UNIQUE` on `journal_entries` becomes
  per-partition. The reversal mirror/target triggers are unchanged.
- **Global entry-id.** Guaranteed by `entry_chain.entry_id UNIQUE`
  (non-partitioned). The `entry_chain → journal_entries(id)` FK is **dropped** (its
  target is no longer globally unique); `entry_chain` keeps its own `entry_id
  UNIQUE`, and the verifier already checks every chained entry exists. The chain
  (`entry_chain`, `audit_events`, `chain_heads`, `checkpoints`) is **not**
  partitioned by this ADR — it is ordered by `position`, walked whole at
  verification, and small relative to the journal.

### Maintenance and archival (the follow-on increments)

- A **partition-maintenance job** creates partitions several months ahead, so a
  posting never meets a missing month (roadmap §5). Run it from the ops crate on a
  schedule; it is idempotent (`CREATE … IF NOT EXISTS`).
- **Archival**: detach an old partition → verify it → export with checksums →
  keep it attached read-only, or move it to cheaper storage. **Never delete within
  the retention period** (from 1.03 research). The restore procedure is rehearsed
  (exit gate, §10).

## Invariant analysis

- **INV-9 (append-only).** The append-only and no-truncate triggers are
  re-created on each partition (they are per-table). Detaching a partition for
  archival is a DDL operation by the owner/admin role, not an UPDATE/DELETE by the
  service role, so INV-9 for the service is unchanged.
- **INV-11 / ADR-0018 (chain).** Untouched: the chain tables are not partitioned,
  and partitioning the journal changes only which physical relation a row lands in,
  not `sequence`, `position`, the per-entry hash or the receipts.
- **INV-12, INV-13, INV-14.** Preserved globally as argued above — by the IDENTITY
  generator and by the non-partitioned `idempotency_records`, `reversal_claims` and
  `entry_chain`, not by the partitioned tables' local indexes.

## Alternatives considered

- **Partition and add the month to each global unique key.** Rejected: it demotes
  INV-13 and INV-14 to per-month guarantees — a correctness regression, the exact
  trap roadmap §3 names.
- **Partition by `sequence`/`position` range instead of by month.** Rejected:
  time-ranged queries and month-at-a-time archival are the goal; a sequence range
  does not map cleanly to a calendar month or to retention rules.
- **Keep the DB composite FKs by denormalising the partition key into every child
  and key table.** Possible, but it spreads `recorded_time` into
  `idempotency_records` and `entry_chain` only to satisfy FKs that the verifier
  already re-establishes. We drop those two FKs instead and lean on the verifier —
  a deliberate, documented trade of one DB-enforced edge for a verified one.
- **Do not partition; rely on autovacuum tuning and bigger hardware.** Rejected by
  the step's premise: unbounded single tables eventually make vacuum and backup
  unmanageable, and history cannot be deleted.

## Consequences

**Positive:**

- Vacuum, backup and time-ranged reads scale per month, not per lifetime; old
  months detach to cheaper storage without losing history.
- Every global invariant keeps a single, small, non-partitioned enforcement point;
  `idempotency_records` already works this way, so `reversal_claims` follows a
  proven pattern.
- The chain and checkpoints are untouched, so tamper-evidence is unaffected.

**Negative:**

- Two DB-level foreign keys are dropped (`idempotency_records → journal_entries`,
  `entry_chain → journal_entries`); their integrity moves to the engine's write
  path and the verifier. The verifier gains two checks.
- `journal_lines` carries a denormalised `recorded_time`; the posting path writes
  it on every line.
- A new table (`reversal_claims`) and a new write in the reversal path.
- A maintenance job must stay ahead of the calendar, and a missed run would block
  posting into a new month — so it is monitored, and the acceptance test posts
  into a future month to prove partitions are created ahead (§5).
- The migration from the unpartitioned schema is heavy and must be rehearsed twice
  with identical verify results on a 100M-row copy (§7); that rehearsal, not this
  ADR, is where the design is proven.
