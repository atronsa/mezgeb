# 0036. Client integration: a strangler cutover driven by a client-side intent table (dual-write), idempotency keyed on the legacy transaction id, and Mezgeb's event cursor for confirmation — with the account/transaction mapping held as reviewed, scanned data

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-21 |
| Answers | Roadmap [3.13](../roadmap/phase-3-scale-and-integration/13-client-integration-design.md) (all sections); [ADR-0001](0001-separate-service-own-database.md) (one service, one database — the client keeps its own); [ADR-0008](0008-idempotency-in-posting-transaction.md) and [1.11](../roadmap/phase-1-core-engine/11-idempotency.md) (idempotency); [ADR-0026](0026-transactional-outbox-and-event-cursor.md) and [3.06](../roadmap/phase-3-scale-and-integration/06-transactional-outbox.md) (the event cursor); [2.01](../roadmap/phase-2-operations-and-security/01-posting-templates.md) (templates — the engine knows no client event) |
| Implemented in | 3.13 is design: the mapping data (`migration/`), the account/transaction mapping document and the client integration spec (`docs/migration/`), and an automated scan (`crates/ops/tests/migration_map.rs`). The replay that uses the mapping is [3.14](../roadmap/phase-3-scale-and-integration/14-historical-replay.md); the live dual-write and comparison run in shadow mode, [3.15](../roadmap/phase-3-scale-and-integration/15-shadow-mode.md)–[3.16](../roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md) |

## Context

"Migrating live money is the riskiest step of the whole project" (roadmap 3.13 §2).
The first client is a wallet provider running its own ledger today: customer and
merchant balances, deposits, transfers, payments and fees, withdrawals,
settlements, disputes, a suspense account for unmatched bank money, and a daily
close. We are not rewriting that application; we are moving the *ledger of record*
underneath it onto Mezgeb, and we have to do it without losing or double-counting
a single santim, and without a flag day.

Two facts shape the whole approach:

- **Mezgeb is a generic ledger and must stay one.** The engine knows no business
  event and no template name ([2.01](../roadmap/phase-2-operations-and-security/01-posting-templates.md));
  it is a separate service with its own database ([ADR-0001](0001-separate-service-own-database.md)).
  So the knowledge "a `merchant_payment` is `merchant_payment.v1` with these
  roles" lives on the *client* side, not in Mezgeb. The integration cannot put
  client business logic into the ledger.
- **The client already has a durable store.** It commits its business writes to
  its own database transactionally. That is the natural place to make posting to
  Mezgeb reliable, by the same outbox discipline Mezgeb uses internally
  ([ADR-0026](0026-transactional-outbox-and-event-cursor.md)) — only on the
  client's side of the boundary.

This step produces the **design and the mapping**, reviewed against anonymised
production data. It builds no client code (the client is a separate repository)
and moves no money. The replay ([3.14](../roadmap/phase-3-scale-and-integration/14-historical-replay.md))
and the live shadow run ([3.15](../roadmap/phase-3-scale-and-integration/15-shadow-mode.md))
are where the mapping is exercised.

## Decision

### 1. Strangler, not a flag day

Legacy stays the system of record while Mezgeb is brought up beside it and proven.
The cutover is a sequence of reversible phases (§6), not a single switch. At no
point before the final flip does the business depend on Mezgeb being right; it
depends on Mezgeb being *comparable*.

### 2. A client-side intent table (dual-write), not Mezgeb-side dual-write

For every business event that moves money, the client writes a **ledger intent**
row into its own database **in the same transaction** as the business write. A
**retry worker** reads unsent intents and posts each to Mezgeb's API, marking it
sent on success. The intent carries the template name and the role→account
bindings the mapping (§5) prescribes — the client translates its event into a
Mezgeb posting; the engine never learns what a "merchant payment" is.

This is the transactional-outbox pattern, on the client's side of the service
boundary. It is chosen over posting to Mezgeb inline (which would couple the
client's commit to Mezgeb's availability) and over teaching Mezgeb the client's
events (which would break the generic-ledger layering).

### 3. Idempotency keyed on the legacy transaction id

Each intent posts with an idempotency key **derived deterministically from the
legacy transaction id** (e.g. `legacy:<ledger>:<txn-id>`), reusing Mezgeb's
idempotency contract ([ADR-0008](0008-idempotency-in-posting-transaction.md),
[1.11](../roadmap/phase-1-core-engine/11-idempotency.md)): same key + same
request ⇒ the first result, no second entry. This makes the whole pipeline safe
to retry **and** makes replay and dual-write agree: a transaction replayed from
history and the same transaction dual-written live carry the *same* key, so they
post once. It is the single mechanism that lets backfill and the live window
overlap without double-posting.

### 4. The event cursor confirms and reconciles

The client consumes Mezgeb's `GET /v1/events` cursor
([ADR-0026](0026-transactional-outbox-and-event-cursor.md)) to confirm each
posting committed and to drive its own reconciliation and read models. Delivery
is at-least-once with a stable `event_id`; the consumer deduplicates on it. The
cursor — not the POST's HTTP response — is the authority that an entry exists,
so a lost response never means a lost or duplicated posting.

### 5. The mapping is reviewed data, scanned in CI

Each legacy account kind maps to a chart account code, and each legacy
transaction type maps to a **resolution**: a client-postable template, an
engine-produced posting (reconciliation, period close), a one-time opening
balance (replay), an append-only reversal (for legacy in-place edits), or an
operator-posted entry where no template exists yet. The mapping lives as data
(`migration/transaction-map.toml`, `migration/account-map.toml`) beside an
anonymised extract of the distinct types and account kinds seen in one month of
production (`migration/production-types.toml`). A scan
(`crates/ops/tests/migration_map.rs`) fails the build unless **every** distinct
legacy type and account is mapped, no mapping is dangling, every template target
is a real client-postable (or released) template, and every account target is a
real chart code — the §7 acceptance criterion, enforced continuously rather than
asserted once.

### 6. Cutover phases, each reversible

1. **Backfill (replay).** Replay legacy history into Mezgeb through the mapping
   ([3.14](../roadmap/phase-3-scale-and-integration/14-historical-replay.md)),
   keyed on legacy ids. Rollback: truncate the Mezgeb dataset; legacy is
   untouched and remains the record.
2. **Shadow dual-write.** Turn on the intent table so new events post to Mezgeb
   too, and compare Mezgeb's balances and events against legacy continuously
   ([3.15](../roadmap/phase-3-scale-and-integration/15-shadow-mode.md)). Legacy
   is still the record. Rollback: stop the worker; drain or discard intents.
3. **Flip the source of truth.** Once shadow shows sustained parity, reads move
   to Mezgeb; writes still dual-write for a hold-down period. Rollback: point
   reads back at legacy — both ledgers are still live and equal.
4. **Decommission legacy writes.** After the hold-down, stop writing to legacy.
   Rollback is no longer free; it is a deliberate, planned operation, which is
   why it is last and gated on the shadow evidence ([3.16](../roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md)).

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Strangler + client-side intent table + replay backfill (chosen)** | No flag day; client commit never blocks on Mezgeb; keeps the ledger generic; one idempotency key reconciles replay and live | Two ledgers run in parallel for a while; the client must build and operate the intent table and worker |
| Replay only, then a hard cutover | Simpler: one mechanism | Needs a write freeze to catch up the tail, or it loses the transactions that happen during replay; a single switch with no comparison window is exactly the flag-day risk the step exists to avoid |
| Dual-write inline (client POSTs to Mezgeb inside its own commit) | No worker to operate | Couples the client's commit latency and availability to Mezgeb; a Mezgeb blip becomes a client outage; distributed-transaction semantics across two services |
| Teach Mezgeb the client's business events (Mezgeb-side mapping) | Client sends raw events, less client work | Breaks the generic-ledger layering (2.01): the engine would have to know client event types; couples the ledger to one client; blocks reuse |

## Consequences

**Positive:** The client's money path keeps working throughout; Mezgeb is proven
against live traffic before it carries any weight; every phase up to the last is
a cheap rollback. The legacy-id idempotency key makes backfill and live traffic
reconcile by construction. The mapping is machine-checked, so an unmapped legacy
type cannot slip to cutover unseen.

**Negative:** The client carries real new work — an intent table, a retry worker,
an event consumer — specified here but built in the client's own repository, and
operates two ledgers during the overlap. Contained by keeping Mezgeb's side a
plain idempotent POST + event cursor it already offers, and by the scan that
keeps the mapping honest. Two open questions remain (customer compensation has no
template yet; service fees are reserved and not enabled) — both are recorded with
resolutions in the mapping and gated on the production-data review, not left
implicit.

**Makes out of date:** nothing in the engine. Adds `migration/` and
`docs/migration/`. The replay (3.14) and shadow mode (3.15) consume this design.
