# 0027. Merchant settlement is batched holds through the withdrawal lifecycle, paid from a cutoff-dated net balance, one payout per merchant per cycle

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-18 |
| Answers | Roadmap [3.07](../roadmap/phase-3-scale-and-integration/07-merchant-settlement.md) (all sections); [ADR-0004](0004-holds-as-postings.md) (holds are postings); [ADR-0014](0014-payment-channels-and-fees.md) (no settlement fee); [ADR-0020](0020-reconciliation.md) (reconciliation); [2.02](../roadmap/phase-2-operations-and-security/02-deposits-withdrawals-and-clearing.md) (withdrawal lifecycle); [2.04](../roadmap/phase-2-operations-and-security/04-refunds-and-disputes.md); [2.15](../roadmap/phase-2-operations-and-security/15-reconciliation.md); INV-8 |
| Implemented in | 3.07, in increments (schema + templates, batch builder, payout lifecycle + API, 30-day sim + runbook) |

## Context

The platform owes each merchant the running balance in its `2030:merch-…`
account, net of fees, refunds and disputes. Settlement pays that out to the
merchant's bank on a cycle (roadmap §1). Three forces shape the design, and most
of the machinery to meet them already exists.

- **Paying a merchant twice is a real loss (§2).** The core safety property is
  that a cycle pays a merchant at most once, and it must hold even if the batch
  builder is run twice, retried after a crash, or raced by a second operator.
  This is an idempotency guarantee, and the only race-free place to make it is a
  database constraint, not an application check.
- **A refund can arrive mid-build (§5).** While a batch is being built, a refund
  or dispute can land against the same merchant. The result must be
  **deterministic** — the same committed history must always produce the same
  payout — and it must never pay out money a refund is about to claim.
- **Reuse, don't reinvent.** The accounting is already worked
  ([E15](../accounting/entries/settlement.md)); the chart already has
  `2030` merchant balances and `2040` pending merchant settlements (prefix
  `stl`, "each sub-account returns to zero"); holds are already modelled as
  postings ([ADR-0004](0004-holds-as-postings.md)); the withdrawal lifecycle
  already moves a held amount to the bank and returns it on failure
  ([2.02](../roadmap/phase-2-operations-and-security/02-deposits-withdrawals-and-clearing.md));
  and bank reconciliation ([ADR-0020](0020-reconciliation.md)) already matches
  the bank statement against `1010`. Settlement should be a thin orchestration
  over these, not a parallel mechanism.

E15 fixes the bookings: a settlement is **created** (the hold) by moving the
merchant's balance `Dr 2030 / Cr 2040:stl-…`, then **sent** by paying it
`Dr 2040:stl-… / Cr 1010`, with failures and returns following the withdrawal
paths (E04/E05). [ADR-0014](0014-payment-channels-and-fees.md) already decided there is no
service fee, so settlement pays exactly the net the ledger records — no fee line.

## Decision

### 1. Settlement is the withdrawal lifecycle against merchant accounts

Four new `name.v1` templates in `crates/ops`, mirroring withdrawals but bound to
the merchant accounts, each moving the whole item and forbidden (INV-8) from
going below zero, so each batch has exactly one outcome:

| Template | Lines | When |
|---|---|---|
| `settlement_hold.v1` | Dr `merchant_balance` (2030) / Cr `pending_settlement` (2040, new) | batch build — commits the payable to a payout (E15 a) |
| `settlement_sent.v1` | Dr `pending_settlement` (2040) / Cr `customer_funds` (1010), whole balance | the bank confirms the payout landed (E15 b) |
| `settlement_failed.v1` | Dr `pending_settlement` (2040) / Cr `merchant_balance` (2030), whole balance | rejected before sending — returns the hold (E04) |
| `settlement_returned.v1` | Dr `customer_funds` (1010) / Cr `merchant_balance` (2030), whole balance | clawed back after sending (E05) |

`2040` is the per-batch hold **and** the "committed but not yet paid" clearing
account — it needs no separate in-transit account because, like a withdrawal's
`9030`, each `2040:stl-…` sub-account returns to zero. It is added to
[`AGED_ACCOUNTS`](../../crates/ops/src/lib.rs) so an unpaid settlement is an open
item that ages and reconciles like any other clearing balance.

### 2. A batch is one merchant × one cycle, made unique by the database

```sql
CREATE TABLE settlement_batches (
    id          UUID PRIMARY KEY,
    merchant    UUID        NOT NULL,          -- the 2030:merch-… account
    cycle       DATE        NOT NULL,          -- the settlement cycle key
    cutoff      TIMESTAMPTZ NOT NULL,          -- history on or before this is payable
    payable     BIGINT      NOT NULL,          -- minor units, > 0
    currency    TEXT        NOT NULL,
    stl_account UUID        NOT NULL,          -- the 2040:stl-… item this batch holds in
    hold_entry  UUID        NOT NULL,          -- the settlement_hold.v1 entry
    status      TEXT        NOT NULL,          -- held | sent | failed | returned
    created_at  TIMESTAMPTZ NOT NULL,
    UNIQUE (merchant, cycle)                   -- at most one payout per merchant per cycle
);
CREATE TABLE settlement_items ( … one row per journal entry the payable nets over … );
```

The `UNIQUE (merchant, cycle)` constraint — not an application "has this merchant
been paid?" check — is what guarantees a single payout. A second build of the
same cycle fails to insert and places no second hold; a TOCTOU race between two
builders resolves to exactly one winner at commit.

### 3. The payable is a pure function of history up to a cutoff

The batch builder, in one transaction:

1. locks the merchant's `2030:merch-…` head `FOR UPDATE` (the same lock a
   posting takes — serialising this build against concurrent payments, refunds
   and other builds);
2. computes **`payable` = the net of the merchant's `2030` postings recorded at
   or before `cutoff`**, where `cutoff = cycle − hold_back_days`, using the same
   as-of balance machinery the 3.05 reports use;
3. if `payable` is at least the minimum payout, posts `settlement_hold.v1` for
   it into a fresh `2040:stl-…` item and writes the batch and its items; else
   writes nothing.

Defining the payable over committed history **at or before a cutoff** is what
makes a mid-build refund deterministic (§5): a refund recorded after the cutoff
is simply not in this batch and rolls to the next cycle; one recorded at or
before it is included. The payout is a reproducible function of the journal, not
of when the builder happened to run, and it can never pay out money a
later-recorded refund will claim.

Three product parameters, with defaults recorded here and open to the operator's
steer (they resolve the open questions in [E15](../accounting/entries/settlement.md)):

- **Hold-back window (T+N).** `hold_back_days`, default **T+1**. `T+0` pays the
  whole current balance. The window leaves time for refunds and disputes before
  money is committed to a payout.
- **Minimum payout.** Default **0** (pay any positive balance). A payable below
  the minimum places no hold; the balance stays in `2030` and rolls to the next
  cycle.
- **Zero or negative payable.** No hold is placed and nothing is paid; the debt
  stays in `2030` and nets against the merchant's future payments. Settlement
  never books a payable that is not strictly positive.

### 4. Payout runs the lifecycle; reconciliation is already covered

After the hold, the operator (driven by the partner-bank integration) posts
`settlement_sent.v1` when the bank confirms, `settlement_failed.v1` to return the
hold before sending, or `settlement_returned.v1` to claw back after sending —
the same shape as the withdrawal operations and under the same operator
authorization. Because settlement touches `1010` **only** on `settlement_sent`,
the existing 2.15 bank reconciliation matches a payout debit on the statement
against that posting with **no new reconciliation path**; unpaid holds sit in
`2040`, now aged.

### 5. API mirrors the withdrawal operations

Endpoints to build a cycle's batches, list batches and their items, and mark a
batch sent / failed / returned, added to the OpenAPI spec and the authz matrix
alongside the withdrawal operations.

## Alternatives considered

- **A separate settlement mechanism (its own balances or state machine).**
  Rejected: it would duplicate holds-as-postings and re-earn the invariants the
  ledger already enforces (INV-8 no negative control balance, append-only, the
  hash chain). Settlement is bookkeeping; it belongs in postings.
- **Pay the live balance at settlement time (no cutoff).** Rejected: a refund
  racing the build would make the payout nondeterministic and could pay money a
  refund is about to claim. The cutoff makes the batch a pure function of
  committed history.
- **Idempotency by an application check** ("has this merchant been paid this
  cycle?"). Rejected for a DB `UNIQUE (merchant, cycle)` constraint — the only
  race-free guarantee; the check has a TOCTOU window that can double-pay.
- **A settlement-in-transit clearing account distinct from 2040**, the way
  withdrawals use 9030. Unnecessary: `2040` is already "committed, not yet sent"
  and returns to zero per batch, so it plays the in-transit role; adding it to
  `AGED_ACCOUNTS` gives the open-item and reconciliation treatment without a
  second account.

## Consequences

**Positive:** at most one payout per merchant per cycle, guaranteed by a database
constraint rather than by timing. The payable is a reproducible function of
committed journal history up to a cutoff, so builds are deterministic and a
mid-build refund has a defined home. Settlement reuses the withdrawal lifecycle,
the hold model, the chart, reconciliation and the as-of balance machinery, so the
new surface is small: two tables, four templates, a builder and a few endpoints.

**Negative:** the payable query reads the merchant's posting history up to the
cutoff rather than a single cached balance; it is bounded per merchant and runs
once per cycle, and reuses the 3.05 as-of path, but it is not O(1). Negative and
below-minimum balances carry forward silently in `2030` with no separate debt
ledger — intentional, but it means a merchant's standing is read from `2030`, not
from a settlement record.

**Makes out of date:** the open questions in
[settlement.md](../accounting/entries/settlement.md) (now decided here);
[`AGED_ACCOUNTS`](../../crates/ops/src/lib.rs) gains `2040`; the ops `RELEASED`
list, the OpenAPI spec and the authz matrix grow. The settlement runbook (§10
exit gate) is written in the final increment.
