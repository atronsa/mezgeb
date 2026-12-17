# 0025. Reports are served from period snapshots plus bounded deltas on the primary; a read replica is deferred until measured need

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-16 |
| Answers | Roadmap [3.05](../roadmap/phase-3-scale-and-integration/05-reporting-and-financial-statements.md) (§3, §4); [ADR-0012](0012-stored-running-balances.md) (stored running totals); [ADR-0016](0016-accounting-periods.md) (periods and snapshots); [ADR-0001](0001-separate-service-own-database.md) (the ledger's own database); INV-2, INV-6, INV-10 |
| Implemented in | 3.05, in increments (balance sheet and income statement, account statement export, fee-revenue and exposure reports) |

## Context

Finance and auditors need a balance sheet, an income statement, account
statements, fee revenue by period and channel, and an escrow/offline exposure
report (roadmap §4). Two forces pull against each other:

- **Reports must agree with the ledger, to the santim.** A report that
  disagrees with the trial balance destroys trust (roadmap §2). So every report
  has to be derived from the journal, not from a parallel store that can drift.
- **Reports must not hurt posting.** A balance sheet that scans the whole
  journal, run while payments are posting, competes for buffers and I/O and
  pushes posting p99 up. The step's own test (§5) bounds that regression.

The ledger already has the machinery to satisfy both at once, and it is worth
stating before deciding where reports run:

- **Stored running totals (ADR-0012, INV-6).** `accounts.debits_total` /
  `credits_total` are the live balance of every account *now*; a trial balance
  "as of now" is one indexed scan of `accounts`, not a sum over history. This is
  already how [`trial_balance`](../../crates/engine/src/reports.rs)'s `AsOf::Now`
  works.
- **Period snapshots (ADR-0016, INV-10).** Closing a period writes
  `period_snapshots (period_id, account_id, debits_total, credits_total)` — each
  account's **cumulative** totals at the close. Snapshots never change. A trial
  balance "at a period end" is one indexed read of that period's snapshot rows
  (already `AsOf::Period`).
- **A read-only database role.** `mezgeb_readonly` already exists and holds only
  `SELECT` (migration 0007). Reports can run under it, so a report can never
  write, lock a row for update, or claim a chain head.

What is *not* yet settled is whether reporting needs its own **read replica**
now. The roadmap leaves this open on purpose ("needed now or later? Decide on
measurements"), and the measurement it needs — posting p99 under concurrent
reporting on reference hardware — is the same reference-hardware run that the
3.03/3.04 acceptance work parks on the AWS environment. We should not block the
report suite on that run, nor stand up a replica we cannot yet justify.

## Decision

**Serve every report on the primary database, under `mezgeb_readonly`, derived
from period snapshots plus a bounded delta of lines posted since the anchoring
snapshot. Defer a read replica. Revisit it only when a measured posting p99
regression under concurrent reporting exceeds the limit agreed in §5, on
reference hardware.**

### Reports from snapshots plus bounded deltas

Every report resolves to one of three shapes, each already cheap because of the
running totals and snapshots above. None re-sums the whole history.

- **Balance sheet.** The trial balance, classified by account type: assets on
  one side; liabilities and equity on the other. "As of now" reads
  `accounts` (running totals); "at a closed period" reads that period's
  snapshots. Both already exist as `AsOf::Now` / `AsOf::Period`; the balance
  sheet is a classification and subtotalling of those rows, not a new scan.
  Assets = Liabilities + Equity follows from INV-2 (every entry balances), so
  the statement balances for the same reason the trial balance does.
- **Income statement.** The revenue and expense **flows** over a window. Because
  snapshots are cumulative, a period's flow for a nominal account is
  `snapshot(end) − snapshot(start)` — two indexed snapshot reads, a subtraction,
  no scan of the period's lines. Between two closed periods this is exact and
  fixed forever. For an open window ending "now", the end point is the running
  total and the start point is the latest snapshot at or before the window
  start: snapshot + bounded delta, where the delta spans only the lines posted
  since that snapshot.
- **Account statement.** One account's opening balance, its lines in a window,
  a running balance and a closing balance. This is exactly the existing
  [`general_ledger`](../../crates/engine/src/reports.rs) /
  `general_ledger_page`, which already read by the covering index and take the
  opening balance from a stored running total (INV-6), not a sum. The step adds
  only PDF/CSV rendering and a CLI entry point over that function.
- **Fee revenue by period and channel; escrow/offline exposure.** Narrow
  aggregates over known account sets (the fee accounts of ADR-0014; the escrow
  and offline sub-accounts of ADR-0010/0019), bounded by a period or by "now".
  They anchor on a snapshot where one exists and read running totals otherwise.

The general rule: **a report anchors on a snapshot (or the running total at
"now") and reads at most the lines since that anchor.** The delta is bounded by
how long a period has been open, not by the age of the ledger, so reporting cost
does not grow with history — the property partitioning (ADR-0024) and the
snapshots were built to give.

### Why the primary, under the read-only role

- **One source of truth.** Reading the same rows the ledger writes means a report
  can never disagree with the ledger because of replication lag or a stale
  copy — the trust requirement (§2, acceptance criteria).
- **No write, no lock.** Under `mezgeb_readonly` a report holds no row lock and
  claims no chain head, so it cannot block or serialize against posting. The only
  contention left is shared buffers and I/O, which is exactly what §5 measures
  and what the snapshot-anchored shape minimises.
- **Nothing new to operate.** No replica to provision, monitor for lag, or fail
  over — decisions we would be making without the measurement that should drive
  them.

### When the replica question re-opens

A read replica becomes the preferred answer the moment the §5 test shows that
running the report suite concurrently with the realistic posting workload pushes
posting p99 past the agreed regression limit **on reference hardware** — the
run that is currently parked on the AWS environment. At that point reports move,
unchanged, to a replica (they already run read-only against a role that exists
there), and a follow-up ADR records the lag bound finance will tolerate and how
a report states the lag it was computed at. Until that evidence exists, standing
up a replica is unjustified operational weight.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Reports on the primary from snapshots + bounded deltas, read-only role; replica deferred (chosen)** | One source of truth, so reports always reconcile; no lock contention with posting; reuses running totals and snapshots already built; nothing new to operate | Reports share buffers/I-O with posting on one machine — the regression §5 bounds and watches |
| Stand up a read replica now and route all reports to it | Fully isolates report I/O from the posting machine | Unjustified without the §5 measurement; adds lag (reports can disagree with the ledger by the lag window — the trust risk §2 names); a replica to provision, monitor and fail over |
| A separate denormalised reporting store (materialised cubes refreshed from the journal) | Fast wide aggregates | A second store that can drift from the ledger — the exact "reports that disagree with the ledger" failure; snapshots already give the aggregates we need without a second copy |
| Compute each report by scanning the journal on demand | No new structures | Cost grows with history; a report run during load scans and competes with posting — the regression we are trying to avoid; discards the snapshots built for this |

## Consequences

**Positive:**

- Reports reconcile to the trial balance to the santim by construction — they
  read the same rows, anchored on the same snapshots, that define the trial
  balance (INV-2, INV-6).
- No new infrastructure and no replication lag to reason about; reports run
  read-only and cannot block posting.
- Report cost is bounded by the open-period delta, not by the age of the ledger,
  so it stays flat as history grows.
- The balance sheet and income statement are thin classifications over the
  existing `trial_balance`; the account statement is the existing
  `general_ledger` with rendering — little new query surface to get wrong.

**Negative:**

- Reports and posting share one machine's buffers and I/O; a heavy report run
  concurrently with peak posting costs some posting p99. This is bounded and
  watched by the §5 test, and the snapshot-anchored shape is chosen to keep the
  scanned set small.
- The read-replica question stays open, gated on a reference-hardware
  measurement that is currently parked on the AWS environment; until it runs, the
  "defer" decision is provisional on that evidence (hence Proposed, not
  Accepted).
- An open-window income statement reads a delta since the last snapshot, so its
  cost rises the longer a period stays open — an argument for closing periods on
  schedule (INV-10), not against this design.

**Makes out of date:** nothing in the spec or code is contradicted. It extends
[`reports`](../../crates/engine/src/reports.rs) (new statement builders over the
existing `trial_balance` / `general_ledger`) and the `/v1/reports` routes; it
adds a CLI export path for account statements. ADR-0012 and ADR-0016 are relied
on, not changed.
