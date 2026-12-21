# Account and transaction mapping

[Client migration](README.md) · Decisions: [ADR-0036](../adr/0036-client-integration-and-account-mapping.md) · Data: [`migration/`](../../migration/)

This document maps the first client's legacy wallet ledger onto Mezgeb: every
legacy **account kind** to a [chart](../accounting/chart-of-accounts.md) account
code, and every legacy **transaction type** to a Mezgeb **resolution**. It is the
human-readable face of the data in `migration/account-map.toml` and
`migration/transaction-map.toml`; the two are kept in step by the scan
`crates/ops/tests/migration_map.rs`, which also checks every target against the
live template registry and the shipped chart.

The acceptance criterion is **zero unmapped types or accounts**. Everything in
the anonymised production extract (`migration/production-types.toml`) appears
below with a resolution; the two open questions at the end are *resolved*
decisions gated on the production-data review, not unmapped types.

## Resolutions

A legacy transaction type lands in Mezgeb in one of these ways:

| Resolution | Meaning |
|---|---|
| **template** | A client-postable posting template. The client builds the typed request and posts it (see [the integration spec](client-integration.md)). |
| **engine** | A posting Mezgeb produces itself — reconciliation (ADR-0020) or the accounting-period close (2.05) — not something the client posts. |
| **opening** | Seeded once as an opening balance by the replay (3.14), not a live client post. |
| **reversal** | A legacy in-place edit becomes an append-only reversal plus a corrected re-post ([1.12](../roadmap/phase-1-core-engine/12-reversals-and-adjustments.md)). |
| **operator** | Posted by an operator tool, used where no template exists yet. The two gaps below. |

A legacy account kind maps to a chart **account**, is **derived** (not an account
in Mezgeb — balances are computed, not stored), or is **dropped**.

## Account mapping

| Legacy account kind | → | Code | Account | Notes |
|---|---|---|---|---|
| `customer_wallet` | account | 2010 | Customer wallets (control, `cust-<id>`) | Highest-volume mapping. |
| `merchant_balance` | account | 2030 | Merchant balances (control, `merch-<id>`) | Net of fees. |
| `bank_settlement_account` | account | 1010 | Bank: customer funds | Holds customer + merchant money and unswept fees. |
| `company_operating_account` | account | 1020 | Bank: operating | Platform's own money, never mixed. |
| `shareholder_capital` | account | 3010 | Owner's capital | Used by the opening balance. |
| `fee_revenue` | account | 4010 | Payment fee revenue | Reduced by refunded fees. |
| `service_fee_revenue` | account | 4020 | Service fee revenue (**reserved**) | **Gap — OQ-2.** |
| `pending_payout` | account | 2020 | Pending withdrawals (control, `wd-<id>`) | Returns to zero. |
| `payout_in_transit` | account | 9030 | Clearing: withdrawals in transit (control, `wdt-<id>`) | Awaiting bank confirmation. |
| `pending_merchant_payout` | account | 2040 | Pending merchant settlements (control, `stl-<cycle>`) | Returns to zero. |
| `unidentified_receipts` | account | 9010 | Suspense: unidentified funds (control, `sus-<id>`) | Cleared to owner or returned. |
| `unexplained_bank_debit` | account | 9040 | Suspense: unexplained bank debits (control, `sbd-<id>`) | Parked by reconciliation (ADR-0020). |
| `disputed_funds` | account | 2060 | Disputed merchant funds (control, `dsp-<id>`) | Held while a dispute is open. |
| `customer_goodwill_expense` | account | 5010 | Customer compensation expense | Posting template is **OQ-1**. |
| `bank_charges_expense` | account | 5020 | Bank charges | Booked by reconciliation. |
| `cached_wallet_balance` | **derived** | — | — | Not an account; Mezgeb derives every balance. Used by replay as the per-wallet correctness check, then discarded. |

Every chart account the client needs is active today except `4020` (reserved,
OQ-2). Mezgeb also has accounts the legacy ledger has no counterpart for —
offline escrow (`2050`) and offline settlement losses (`5030`) — because offline
payments are a Mezgeb capability this online-only client did not have; they are
unused by this migration (see mismatches).

## Transaction mapping

| Legacy transaction type | → | Target | Posting shape |
|---|---|---|---|
| `wallet_topup_bank` | template | `deposit_confirmed.v1` | Dr 1010, Cr 2010:cust |
| `deposit_unmatched` | template | `deposit_unmatched.v1` | Dr 1010, Cr 9010:sus |
| `suspense_cleared` | template | `suspense_resolve.v1` | 9010:sus → owner, or returned |
| `p2p_send` | template | `p2p_transfer.v1` | Dr 2010:cust, Cr 2010:cust |
| `merchant_payment` | template | `merchant_payment.v1` | Dr 2010:cust, Cr 2030:merch + Cr 4010 |
| `invoice_settled` | template | `payment_request_settle.v1` | As merchant_payment, with a request id |
| `refund` | template | `merchant_refund.v1` | Dr 2030:merch + Dr 4010, Cr 2010:cust |
| `withdrawal_requested` | template | `withdrawal_request.v1` | Dr 2010:cust, Cr 2020:wd |
| `withdrawal_sent` | template | `withdrawal_sent.v1` | Dr 2020:wd, Cr 9030:wdt |
| `withdrawal_confirmed` | template | `withdrawal_confirmed.v1` | Dr 9030:wdt, Cr 1010 |
| `withdrawal_failed` | template | `withdrawal_failed.v1` | Funds returned to the wallet (covers "returned" too) |
| `chargeback_opened` | template | `dispute_open.v1` | Dr 2030:merch, Cr 2060:dsp |
| `chargeback_resolved_customer` | template | `dispute_resolve_payer.v1` | 2060:dsp → customer |
| `chargeback_resolved_merchant` | template | `dispute_resolve_merchant.v1` | 2060:dsp → merchant |
| `settlement_initiated` | template | `settlement_hold.v1` | Dr 2030:merch, Cr 2040:stl |
| `settlement_paid` | template | `settlement_sent.v1` | Dr 2040:stl, Cr 1010 |
| `settlement_failed` | template | `settlement_failed.v1` | Merchant balance restored |
| `settlement_returned` | template | `settlement_returned.v1` | Re-credited after a bounce |
| `bank_debit_flagged` | template | `bank_debit_unmatched.v1` | Parked in 9040 (ADR-0020) |
| `bank_debit_cleared` | template | `bank_debit_resolve.v1` | 9040 explained and cleared |
| `bank_fee_charged` | engine | reconciliation | 5020, booked by reconciliation; re-derived on replay, not migrated as an intent |
| `daily_close` | engine | period-close | Control-plane status change (2.05); no entry migrates |
| `opening_balance` | opening | replay | Seeded once as Mezgeb's opening balance (3.14) |
| `manual_adjustment` | reversal | — | Reversal + corrected re-post (1.12), flagged for operator review |
| `goodwill_credit` | operator | — | **Gap — OQ-1** |
| `service_fee_charged` | operator | — | **Gap — OQ-2** |

## Gaps and mismatches

Listed and resolved, as the step requires. The two gaps are decisions pending the
production-data review, not holes in the mapping; the scan treats them as mapped
(`gap = true` with a required explanation).

### OQ-1 — customer compensation has no posting template

The legacy `goodwill_credit` debits an expense (5010) and credits a customer
wallet (worked entry E14). There is **no client-postable template** for it yet.
Volume is low (hundreds a month).

**Resolution.** At cutover these are posted by an operator tool as adjustment
entries to 5010 → 2010:cust; a dedicated `customer_compensation.vN` template is a
follow-up, not blocking and not client-driven (compensation is an operator
decision, not a customer action). The account mapping (5010) is already fixed.

### OQ-2 — service fees are reserved, but the legacy ledger charges them

`service_fee_revenue` maps to `4020`, which is **reserved** — service fees are
not enabled (ADR-0014). The legacy ledger nonetheless has `service_fee_charged`
rows.

**Resolution, gated on the production-data review:** either

1. **Enable service fees** — a reviewed chart change opening 4020 — and add a
   `service_fee.vN` template; or
2. **Re-classify** these rows as payment fees (4010) if that is what they
   actually were in the legacy data.

The review of the anonymised sample decides which. Until then 4020 stays
reserved, flagged `gap = true` in the data so the scan does not treat a reserved
target as a plain active account.

### Mismatch — Mezgeb capabilities the legacy ledger lacks

Offline payments (vouchers, offline receipts, shortfall repayment) are a Mezgeb
capability (2.10–2.13) with engine-only templates and their own accounts (2050
offline escrow, 5030 offline settlement losses). This online-only client has no
legacy counterpart, so these do not appear in the extract and nothing maps to
them. They are listed here so the absence is deliberate, not an oversight: if the
client later adopts offline, those flows are driven by Mezgeb's offline protocol,
not by migrating a legacy type.

### Mismatch — in-place edits vs. an append-only ledger

The legacy ledger allows `manual_adjustment` to edit a prior posting in place.
Mezgeb is append-only ([1.12](../roadmap/phase-1-core-engine/12-reversals-and-adjustments.md)):
there is no edit. Each legacy adjustment becomes a reversal of the original plus
a corrected re-post, and each is **flagged for operator review** during replay
rather than applied blind, because a legacy in-place edit does not always record
what it was correcting.

## How this is kept honest

Change any of the three data files and the scan re-checks the whole mapping. A
new legacy type in a future extract fails the build until it is mapped; a mapping
that points at a template or code that does not exist fails; a mapping for a type
no longer in production fails as dangling. See
[the migration README](README.md#the-mapping-is-data-and-it-is-scanned).
