# 0026. Client events are a transactional outbox read through a cursor API, anchored to the hash-chain position; no message broker

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-18 |
| Answers | Roadmap [3.06](../roadmap/phase-3-scale-and-integration/06-transactional-outbox.md) (§2, §3, §10); [ADR-0018](0018-hash-chain-and-signed-receipts.md) (the hash chain); [ADR-0022](0022-group-commit-batching.md) (the chain head is the posting serialization point); [2.07](../roadmap/phase-2-operations-and-security/07-rest-api-implementation.md) (REST API); INV-11, INV-12 |
| Implemented in | 3.06, in increments (outbox write, events API, retention job, chaos harness) |

## Context

Clients need to learn about ledger events — an entry posted, a hold expired, a
receipt settled, an offline conflict — **reliably**: no event lost and none
silently dropped, even across a crash (roadmap §1, §2). The naive approach,
"write to the database, then publish to clients", loses or duplicates events
when a crash falls between the two steps — the dual-write problem.

Three forces shape the answer:

- **Atomicity with the ledger.** An event exists if and only if its ledger
  change committed. The only way to guarantee that without distributed
  transactions is to write the event in the **same** database transaction as the
  posting — a transactional outbox.
- **No new infrastructure.** Mezgeb is one service with its own database
  ([ADR-0001](0001-separate-service-own-database.md)). A message broker (Kafka,
  NATS, SQS) is another system to run, secure, monitor and reason about, and the
  roadmap's exit gate (§10) asks us to justify not adding one.
- **The lost-event trap of a naive outbox.** An outbox keyed by a plain
  `IDENTITY`/sequence column is read with `WHERE seq > cursor ORDER BY seq`. But
  an identity value is assigned at `INSERT`, so a transaction holding a *lower*
  sequence can commit *after* one with a higher sequence. A reader that advances
  its cursor past the higher value while the lower one is still in flight will
  **never see the lower event** — a silent loss. The §7 acceptance run (zero
  events lost in a 1M-event chaos test) exists precisely to catch this.

Mezgeb already has the machinery to defuse that trap.

- **The hash chain is a commit-ordered, gap-free counter.** Every posting ends,
  inside its own transaction, by locking the single `chain_heads` row
  `FOR UPDATE` (`lock_head`, [ADR-0018](0018-hash-chain-and-signed-receipts.md)),
  taking `position = head + 1`, writing `entry_chain(position, …)`, and moving
  the head — the lock held until commit (INV-11, one linear chain). Because the
  lock is held to commit, position *N+1*'s transaction cannot acquire the head
  until position *N*'s transaction has committed. So **chain position order is
  exactly commit order**, with no gaps.
- **This is the posting serialization point already** ([ADR-0022](0022-group-commit-batching.md)):
  the chain head is the one row every posting serialises on. We are not adding a
  lock; we are reusing the one that is already there.

## Decision

### 1. A transactional outbox, written under the chain-head lock

A row is written to an `outbox` table **in the posting transaction**, during
`append_entry`, while the `entries` chain head is held `FOR UPDATE`. The outbox
`id` is `BIGINT GENERATED ALWAYS AS IDENTITY` and is the delivery **cursor**.

Because the insert happens under the chain-head lock, outbox ids are assigned in
chain-append order, which is commit order. Therefore:

- **No lost events.** A reader doing `WHERE id > cursor ORDER BY id` can never
  skip a late-committing lower id, because a lower id *is* an earlier commit. The
  trap above is structurally absent — not merely unlikely.
- **Gaps are harmless.** A transaction that consumed an id and then rolled back
  leaves a gap, but it never committed, so the reader never expects that id and
  never waits for it.
- **Atomic with the ledger.** The event and its entry commit together or not at
  all. A crash before commit loses both; a crash after commit keeps both. The
  event is durable the instant the posting is.

Sketch (finalised in the build increment):

```sql
CREATE TABLE outbox (
    id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, -- the cursor
    event_id    UUID        NOT NULL UNIQUE,   -- stable id for consumer dedupe
    event_type  TEXT        NOT NULL,          -- posted | hold_expired | receipt_settled | conflict | reversed
    entry_id    UUID        NOT NULL,          -- the committed entry it reports
    chain_position BIGINT   NOT NULL,          -- entry_chain.position, for audit cross-check
    account_ids UUID[]      NOT NULL,          -- the accounts the entry touched
    payload     JSONB       NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX outbox_account_ids ON outbox USING gin (account_ids);
```

Every event corresponds to a committed entry; the `event_type` is derived from
the entry's kind and context (standard post, reversal, a hold release, a receipt
settlement, a conflict resolution). An event that is ever introduced *without* a
posting would still be written under the same serialization and take its id the
same way, so the cursor guarantee does not depend on one-event-per-entry.

### 2. Delivery is a pull cursor, not a push

`GET /v1/events?after=<cursor>&limit=<n>` returns events with `id > after` in
ascending `id` order, up to `limit`, plus the `next` cursor when more remain —
mirroring the existing [`LedgerPage`](../../crates/engine/src/reports.rs) cursor
style. An optional `account=<id>` filter returns only events touching that
account, still in the global commit order, so **per-account ordering is
preserved** (a single account's events are a subsequence of one monotonic
stream). Reads run under `mezgeb_readonly`.

Clients pull; the ledger does not call out. This is the simpler and safer option
(roadmap §3): no outbound connections, no delivery-retry state machine, no
endpoint authentication or SSRF surface, and a client that was down simply
resumes from its stored cursor. Signed webhooks remain a possible later addition
layered *on top of* the same outbox (§6), not a prerequisite.

### 3. At-least-once, with consumer idempotency

Delivery is **at-least-once**: a client that processes a page but crashes before
persisting its cursor will re-read those events. Each event carries a stable
`event_id` (and the `entry_id`); consumers must dedupe on it. This is documented
with the endpoint, and the §5 test drives a client stub that is handed duplicates
and must stay correct.

### 4. A retention job

Outbox rows are pruned past a bounded horizon by a retention job, following the
3.04 maintenance pattern ([`archival.rs`](../../crates/engine/src/archival.rs)).
The horizon is longer than the slowest supported consumer lag, so no client can
be outrun. Events are not deleted on delivery — delivery is not acknowledged —
so a slow or duplicated consumer stays correct until the horizon.

## Alternatives considered

- **A message broker (Kafka/NATS/SQS).** Rejected: a whole additional system to
  run, secure and monitor, for fan-out this service does not yet need. The outbox
  gives at-least-once and ordering already. Revisit only if a consumer needs
  sub-second fan-out to many independent subscribers — recorded as the §10 exit
  gate.
- **Webhooks first.** Rejected as the primary mechanism: it moves delivery state,
  retries, back-off and endpoint security into the ledger. A pull cursor keeps
  all of that on the client.
- **A plain `IDENTITY`/sequence cursor without the chain-head lock.** Rejected:
  the lost-event trap above. The whole point of anchoring to the chain head is to
  make the cursor commit-ordered.
- **A dedicated outbox sequence/counter row.** Unnecessary: the chain head
  already serialises every posting, so a second counter would add a second hot
  row for no gain.

## Consequences

- Events cost one extra insert per posting, under a lock that posting already
  holds — no new serialization point, so no new contention beyond the chain head
  that 3.03 already addresses.
- The cursor is a dense-ish `bigint`; clients store one integer to resume.
- The outbox is a second consumer of the chain-head lock's ordering guarantee, so
  it is covered by the same reasoning (and the same chaos test) as the chain.
- **Exit gate (§10): a broker is still not needed.** A pull cursor over a
  transactional outbox, anchored to the existing commit-ordered hash chain, meets
  zero-loss, at-least-once and per-account ordering with no extra infrastructure.
