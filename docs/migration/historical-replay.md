# Historical replay and migration verification

[Client migration](README.md) · Decisions: [ADR-0037](../adr/0037-historical-replay-and-verification.md) · Mapping: [account-mapping.md](account-mapping.md)

`mezgeb-cli import` replays a legacy ledger snapshot into Mezgeb and proves every
balance reproduces (step 3.14). It is the first phase of the cutover
([ADR-0036](../adr/0036-client-integration-and-account-mapping.md) §6): backfill,
rolled back by truncating the Mezgeb dataset, with legacy still the record.

```
mezgeb-cli import --snapshot FILE --chart FILE [--mapping FILE] \
                  [--client NAME] [--report FILE] [--database-url URL]
```

- `--snapshot` the legacy snapshot a source adapter produced (see below).
- `--chart` the chart accounts are opened from (`charts/wallet-provider.toml`).
- `--mapping` the step-3.13 transaction mapping; default `migration/transaction-map.toml`.
- `--client` the migration client that owns the postings; default `migration`. It
  must already exist (an admin creates it).
- `--report` where to write the full per-account report; stdout gets a summary.

## What it does

1. **Posts through the mapped templates**, each with an idempotency key derived
   from the legacy id (`legacy:<ledger>:<id>`) and the original timestamp as the
   entry's event time. Accounts are opened on first use. Transactions replay in
   (original time, then id) order.
2. **Records exceptions, never fakes them.** A type the mapping resolves to an
   engine subsystem, a reversal or an operator tool is not replayed as a client
   posting; a transaction the engine refuses (e.g. a wallet the legacy ledger let
   go negative, which INV-8 forbids) is not forced through. Each lands in the
   exceptions log with its cause, and its known effect is the accepted gap.
3. **Compares account by account.** Mezgeb balance vs legacy balance; a
   difference is acceptable only if it equals the net effect of the exceptions
   touching that account (**explained**), else it is an **unexplained mismatch**.
   The replayed fee-revenue total (4010) is checked against the legacy total.
4. **Reruns are no-ops.** The legacy-id keys mean a second replay posts nothing
   and leaves balances identical — so the import can be repeated as the snapshot
   is refreshed.

The run passes only with zero unexplained mismatches and a matching fee total.
For a real cutover the explained exceptions are then **signed off** by a reviewer
— the report is written to support that.

## The snapshot (what a source adapter produces)

A source adapter normalises a legacy export into templates' terms. The native
adapter reads that shape directly from TOML; a real client writes an adapter that
translates its own export into it. The worked example is
[`migration/sample-snapshot.toml`](../../migration/sample-snapshot.toml):

- `ledger` — the legacy ledger name, used in every key.
- `[[opening]]` — the opening-balance entry's lines (posted once, directly).
- `[[transaction]]` — `id`, `type`, `at` (RFC 3339), the template's `accounts`
  (role → reference), `amounts` (name → minor units) and any required
  `metadata`. For a transaction that will not be replayed, `lines` carry the
  legacy entry's actual debits and credits, which explain its gap.
- `[[balance]]` — the legacy balance of each account (normal side, minor units),
  for the comparison.
- `fee_revenue_total` — the legacy total of replayed payment-fee revenue (4010).

## The sample, replayed

The sample exercises an opening balance, a deposit, a transfer, a merchant
payment with a fee, the three-step withdrawal lifecycle, and two exceptions — a
bank fee (the mapping resolves it to reconciliation, not a client posting) and a
transfer that overdraws a wallet (refused under INV-8). It reconciles to **4
matched, 4 explained, 0 unexplained**, with the fee total matching:

```
| Account        | Legacy  | Mezgeb | Explained gap | Status    |
| 1010           | 599.50  | 600.00 | -0.50         | explained |
| 2010:cust-0001 | 450.00  | 250.00 | 200.00        | explained |
| 2010:cust-0002 | -30.00  | 170.00 | -200.00       | explained |
| 2030:merch-0001| 178.00  | 178.00 | 0.00          | match     |
| 4010           | 2.00    | 2.00   | 0.00          | match     |
| 5020           | 0.50    | 0.00   | 0.50          | explained |
| 2020:wd-0001   | 0.00    | 0.00   | 0.00          | match     |
| 9030:wdt-0001  | 0.00    | 0.00   | 0.00          | match     |
```

The end-to-end test `crates/cli/tests/import_cli.rs` replays this sample through
the real chart and mapping against a throwaway database, checks the
reconciliation, and replays a second time to prove idempotency.

## Exit gate

A replay of a fresh, full **production** snapshot — produced by the client's own
source adapter — must pass, with its explained exceptions signed off. That run
needs production-sized data and happens on the reference environment, like the
other phase-3 reference-hardware runs; the mechanism is proven here on the sample.
