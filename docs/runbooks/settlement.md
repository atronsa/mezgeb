# Runbook: Merchant Settlement

[Runbooks](README.md) · Code: [`crates/engine/src/settlement.rs`](../../crates/engine/src/settlement.rs), [`crates/cli/src/settle.rs`](../../crates/cli/src/settle.rs) · Step: [3.07](../roadmap/phase-3-scale-and-integration/07-merchant-settlement.md) · Decision: [ADR-0027](../adr/0027-merchant-settlement-batches.md)

A merchant's balance (chart `2030`) is what the platform owes it. Settlement
pays that balance out through the partner bank on a cycle, in two steps: a
**hold** moves the payable into a per-cycle pending account (`2040`), and an
**outcome** — the bank cleared it, or bounced it — either pays it out of the
bank (`1010`) or returns it to the merchant. The ledger is the system of
record; the bank statement decides each outcome, through reconciliation.

| | |
|---|---|
| Who | The on-call operator |
| When | Once per cycle (daily): build after the previous day closes; clear once the bank confirms the payout file |
| Takes | Seconds for a day's merchants |
| Commands | `mezgeb-cli settle`, `mezgeb-cli payout` |
| Connects as | `mezgeb_app` (opens the pending account, posts the holds and outcomes, writes the batch rows) |
| Safe to repeat | Yes: a cycle is built once per merchant and a payout is cleared once (both idempotent) |

The cutoff and the minimum are the two cycle knobs (ADR-0027): the default is
**T+1** (`--hold-back-days 1`, a payment on the cycle's own day waits for the
next cycle) and **no minimum** (`--minimum 0`, any positive balance is paid).

## 1. Build the cycle

Place a hold for every merchant owed money as of the cutoff:

```sh
export MEZGEB_DATABASE_URL=postgres://mezgeb_app:…@<host>/mezgeb
mezgeb-cli settle --cycle 2026-11-17 --chart /etc/mezgeb/chart.toml
```

```text
merch-abebe: held 1,240.00 (0193…)
merch-lensa: nothing to pay (owed 0.00)
cycle 2026-11-17: 1 paid, 1 skipped (cutoff held back 1 day(s))
```

- The payable is the merchant's net `2030` balance over entries **recorded at
  or before the cutoff** (`cycle − hold-back-days`). It is a function of
  committed history, so a refund recorded after the cutoff is not in this
  cycle — it lowers the next one. Running the same cycle twice is safe: a
  merchant already held is reported `already held` and is not paid again
  (one batch per `(merchant, cycle)`, enforced by the database).
- `--minimum MINOR` leaves a merchant owed no more than that unpaid.
- The chart (`--chart`) is the one the ledger was opened with; `settle` opens
  the cycle's `2040:stl-…` account from it.

## 2. Clear the payouts

Once the bank reports the cycle's payout file — which cleared, which bounced —
record the outcome of every held batch for the cycle:

```sh
mezgeb-cli payout --cycle 2026-11-17 --chart /etc/mezgeb/chart.toml \
    --bounced merch-tigist
```

```text
merch-abebe: sent 1,240.00 (0194…)
merch-tigist: failed 300.00 (0195…)
cycle 2026-11-17: 1 sent, 1 failed
```

- Every held batch of the cycle is closed. A batch is **sent** by default —
  the whole pending `2040` balance is paid out of the bank (`1010`). Name a
  merchant with `--bounced SUB` (repeat for several) to mark its payout
  **failed** instead: the whole pending balance returns to the merchant's
  `2030` balance, and it is owed again for a later cycle.
- Repeat `--bounced` once per bounced merchant. A merchant not named clears.
- Running it again is safe: a batch already closed is skipped, and no outcome
  is posted twice.

## 3. Reconcile with the bank

Settlement touches the bank account (`1010`) only when a payout is **sent**.
The daily [reconciliation](reconciliation.md) run then matches those payments
against the bank statement like any other `1010` movement — no new path. A
sent payout the bank never confirms shows as a reconciliation break, and is
resolved there.

## What a good day looks like

- Every merchant owed money as of the cutoff has exactly one batch for the
  cycle, and every batch is closed `sent` or `failed`.
- The platform holds no equity and charges no settlement fee, so its one
  asset equals its liabilities: **`1010` = `2030` + `2040`**. A 30-day
  simulated run holds this to the santim (see the
  [evidence](../evidence/3.07-merchant-settlement.md)).

## When it is not

- **`settle` refuses a merchant: insufficient funds.** The merchant's balance
  cannot go below zero. This means a refund or adjustment recorded at or
  before the cutoff is larger than the balance — investigate the merchant's
  postings; it is not a settlement bug.
- **A payout bounces after it was sent.** The cash came back from the bank.
  Post `settlement_returned.v1` (the platform owes the merchant again) through
  the API as an operator; it is the reverse of a sent payout and reconciles
  the returned `1010` line.
- **The cycle was built with the wrong cutoff.** Nothing is lost: holds are
  reversible like any entry, and the merchant's balance is restored by a
  `settlement_failed.v1` outcome. Rebuild with the right `--hold-back-days`.
