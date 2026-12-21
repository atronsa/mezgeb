# 0037. Historical replay: a legacy snapshot is posted through the mapped templates, keyed on the original transaction id with the original time as the event time; balances are proven account-by-account and every gap is an explained exception, never a fake

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-21 |
| Answers | Roadmap [3.14](../roadmap/phase-3-scale-and-integration/14-historical-replay.md) (all sections); builds on [ADR-0036](0036-client-integration-and-account-mapping.md) (the mapping and the legacy-id idempotency key); [ADR-0008](0008-idempotency-in-posting-transaction.md), [1.11](../roadmap/phase-1-core-engine/11-idempotency.md) (idempotency); [2.01](../roadmap/phase-2-operations-and-security/01-posting-templates.md) (templates); INV-8 (no account below zero) |
| Implemented in | 3.14: `mezgeb-cli import` (`crates/cli/src/import.rs`), the sample snapshot (`migration/sample-snapshot.toml`), the end-to-end test (`crates/cli/tests/import_cli.rs`). The replay of a full, fresh production snapshot runs on the reference environment (the exit gate), like the other phase-3 reference-hardware runs |

## Context

Before the first client can go live on Mezgeb, its whole ledger history has to
reproduce in the new model. "If history doesn't reproduce, either the old ledger
or the new model is wrong. You must know which before going live" (roadmap 3.14
§2). [ADR-0036](0036-client-integration-and-account-mapping.md) fixed the
approach — replay through the step-3.13 mapping, keyed on the legacy transaction
id — and deferred the mechanics here.

## Decision

### 1. Replay posts through the mapped templates, keyed and time-preserving

`mezgeb-cli import` reads a legacy snapshot that a **source adapter** has
normalised into templates' terms (role → account reference, amount names,
required metadata). For each legacy transaction it looks up the template the
mapping assigns its type, drafts it, and posts it with:

- an **idempotency key derived from the legacy id** — `legacy:<ledger>:<id>` — so
  the whole replay is safe to rerun and agrees with the live dual-write
  (ADR-0036 §3); and
- the **original timestamp as the entry's event time**, so effective dates are
  the legacy ones, not the replay's wall clock.

Accounts are opened on first use, keyed on their reference, so opening is
idempotent too. Transactions are replayed in **(original time, then id)** order,
so a lifecycle (request → sent → confirmed) and a balance-dependent posting see
the state they did in the legacy ledger.

### 2. Non-template types are not replayed as postings — they are exceptions

A legacy type the mapping resolves to an engine subsystem (reconciliation, the
period close), a one-time opening balance, a reversal, or an operator tool is
**not** posted as a client transaction. It is recorded in the exceptions log with
its cause, and its known effect (from the legacy entry's lines) is the accepted
gap the comparison then expects. Opening balances are the one thing the importer
posts directly — a single balanced entry, once — because they seed the starting
state rather than replay an event.

### 3. History that violates a current invariant is recorded, never forced

If a legacy transaction will not fit a template or breaks a current invariant —
the common case is INV-8, a wallet the legacy ledger let go negative — the
importer does **not** post it and does **not** weaken the engine to make it fit.
It records the refusal (with the engine's own error) as an exception and uses the
legacy lines to explain the resulting balance gap. The new model's rules stay
intact; the discrepancy is visible and attributed.

### 4. Correctness is proven account-by-account, and a gap must be explained

After the replay, the importer compares the Mezgeb balance of every account the
snapshot declares against the legacy balance. A difference is acceptable only if
it equals the net effect of the exceptions that touch the account — then it is
**explained**; otherwise it is an **unexplained mismatch** and the run fails. The
replayed payment-fee total (4010) is checked against the legacy total. The run
passes only when there is no unexplained mismatch and the fee total matches
(roadmap §5, §7). The acceptance for a real cutover adds a human **sign-off** of
the explained exceptions, which the report is written to support.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Replay through templates, keyed on legacy id, exceptions explained (chosen)** | Proves legacy history fits the new model's templates and invariants; one key reconciles replay with live dual-write; gaps are visible and attributed | The source adapter must normalise the legacy export into templates' terms |
| Post the legacy lines directly (bypass templates) | Reproduces every balance by construction | Proves nothing about whether history fits Mezgeb's templates or invariants — the very thing go-live depends on |
| Relax invariants during import so all history posts | No exceptions to sign off | Hides exactly the discrepancies that must be seen; leaves the ledger holding states its rules forbid |

## Consequences

**Positive:** A single command turns a legacy snapshot into a Mezgeb dataset and
a reviewable report — matches, explained gaps, and an exceptions log with causes.
Rerunning is a no-op, so the import can be repeated safely as the snapshot is
refreshed. The legacy-id key means the backfill and the live dual-write never
double-post.

**Negative:** The source adapter is per-legacy-ledger work (the native adapter
reads the normalised shape; a real client needs one that translates its export).
The full-snapshot replay needs production-sized data and runs on the reference
environment — the exit gate — not on a laptop or in CI, like the other
phase-3 reference-hardware runs. Contained by proving the mechanism end to end on
a representative sample in CI.

**Makes out of date:** nothing in the engine. Adds `mezgeb-cli import` and the
`migration/` sample snapshot. The shadow mode (3.15) reuses the same mapping,
keying and comparison against live traffic rather than a snapshot.
