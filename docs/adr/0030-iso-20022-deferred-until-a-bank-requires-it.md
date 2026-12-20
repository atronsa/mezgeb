# 0030. ISO 20022 is deferred until a partner bank requires it, then built as an edge adapter

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-20 |
| Answers | Roadmap [3.08](../roadmap/phase-3-scale-and-integration/08-multi-currency-and-multi-tenant.md); [ADR-0020](0020-reconciliation.md) (bank-statement import); [ADR-0027](0027-merchant-settlement-batches.md) (settlement payouts); [2.15](../roadmap/phase-2-operations-and-security/15-reconciliation.md) |
| Implemented in | 3.08 (decision only); no code |

## Context

ISO 20022 is the message standard banks are moving to. Three families would touch
this platform if a partner bank required them:

- **camt** (cash management) — `camt.053`/`camt.052` bank statements and reports.
- **pain** (payments initiation) — `pain.001` customer credit-transfer
  initiation, the instruction to pay a batch of beneficiaries.
- **pacs** (payments clearing and settlement) — interbank messages, relevant only
  to a direct scheme participant.

Adopting ISO 20022 as the platform's own internal model would be a large, standard-
shaped rework for no present benefit: no partner bank requires it today, and the
ledger's own model already expresses everything these messages carry.

The places ISO 20022 would plug in already exist as format boundaries:

- The **reconciliation import** ([ADR-0020](0020-reconciliation.md)) already ingests
  a bank statement into `1010` through a CSV mapping — a format adapter feeding a
  stable internal shape.
- The **settlement payout** ([ADR-0027](0027-merchant-settlement-batches.md)) already
  produces, per cycle, the set of beneficiary payments the operator hands to the
  bank — the content of a payment-initiation file.

## Decision

**ISO 20022 is deferred until a partner bank requires it.** When one does, it is
built as an **adapter at the bank-integration edge**, not adopted as the core
ledger's model. The ledger stays message-format-agnostic; ISO 20022 is a boundary
translation, exactly as the bank CSV mapping is today.

The mapping is already identified, so the work is bounded when it comes:

| Message | Direction | Plugs into |
|---|---|---|
| `camt.053` / `camt.052` | Bank → platform | A parser that feeds the existing [reconciliation](0020-reconciliation.md) import, alongside the CSV mapping |
| `pain.001` | Platform → bank | A generator for the [settlement](0027-merchant-settlement-batches.md) payout cycle's beneficiary set |
| `pacs.*` | Interbank | Only if the platform becomes a direct scheme participant — far off |

### Build when

- **Build the `camt` adapter** when a partner bank delivers statements in ISO 20022
  rather than the CSV the reconciliation import takes today.
- **Build the `pain.001` generator** when a partner bank requires payment
  initiation in ISO 20022 for settlement payouts.
- **Consider `pacs`** only if the platform joins a clearing scheme directly, which
  is not on the roadmap.

In each case the adapter lives at the edge and reuses the existing recon import or
settlement payout path; the core ledger is unchanged.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Defer; build an edge adapter when required** | No premature, standard-shaped complexity; the plug-in points are already identified, so the future work is bounded | The first partner that requires it needs adapter work before going live with that partner |
| Adopt ISO 20022 as the internal model now | "Bank-standard" throughout | Large rework for no requirement; the ledger's own model already suffices and is simpler to reason about |
| Rule it out | Simplest | Wrong: banks will require it — this is a recorded trigger, not a refusal |

## Consequences

**Positive:** no standard-shaped complexity is carried before a bank asks for it,
and the boundaries where ISO 20022 would attach (the recon import, the payout file)
are already named, so the future work is scoped in advance.

**Negative:** the first partner bank that mandates ISO 20022 needs adapter work
before it can be integrated; the cost is contained by starting from the mappings
recorded here rather than from scratch.

**Makes out of date:** nothing now. A future adapter supersedes this with an ADR on
the specific message versions and the mapping to the recon import and payout paths.
