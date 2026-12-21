# Client integration spec

[Client migration](README.md) · Decisions: [ADR-0036](../adr/0036-client-integration-and-account-mapping.md) · Mapping: [account-mapping.md](account-mapping.md)

What the first client builds to post onto Mezgeb and stay consistent with it.
The client is a separate application and repository; this specifies the changes
it makes, it does not implement them. The shape follows ADR-0036: a strangler
cutover driven by a **client-side intent table** (dual-write), idempotency keyed
on the **legacy transaction id**, and Mezgeb's **event cursor** for confirmation.

Mezgeb offers the client exactly two things, both already shipped:

- **`POST /v1/operations/<template>`** with an `Idempotency-Key` header — post a
  balanced entry from a template. Same key + same body ⇒ the first result, no
  second entry (ADR-0008). Accounts are opened with `POST /v1/accounts`.
- **`GET /v1/events?after=<cursor>`** — read committed entries in commit order,
  at-least-once, each with a stable `event_id` (ADR-0026).

Everything below lives on the client's side of that boundary. Mezgeb learns no
business event.

## 1. The intent table

The client adds one table to **its own** database:

```
ledger_intent
  intent_id        the legacy transaction id (primary key)
  template         e.g. 'merchant_payment.v1'
  body             the posting request (roles → account ids, amounts, metadata)
  idempotency_key  derived from intent_id (§3)
  status           pending | sent | failed
  attempts         retry count
  last_error       last failure, for operability
  created_at, sent_at
```

The rule that makes it reliable: the client inserts the `ledger_intent` row **in
the same database transaction as the business write** it describes. Either both
commit or neither does. There is no window where the business event exists but
its intent does not, or the reverse — the same transactional-outbox guarantee
Mezgeb gives its own events (ADR-0026), applied on the client side.

`intent_id` is the legacy transaction id, so an event is recorded as an intent at
most once, and replay and live traffic (§5) refer to the same row.

## 2. The ledger client

A thin library in the client that turns a business event into a Mezgeb posting,
using the [mapping](account-mapping.md):

- Looks up the template for the event's legacy type.
- Binds each template **role** to an account id — a control sub-account such as
  `2010:cust-<id>` or `2030:merch-<id>`, built from the client's own customer and
  merchant ids. The client owns this translation; the engine only ever sees
  account ids, never a customer.
- Builds the typed request body and the idempotency key (§3), and writes the
  `ledger_intent` row. It does **not** call Mezgeb inline — the worker does.

Accounts are opened lazily: before first use of a customer or merchant
sub-account, the client ensures it exists (`POST /v1/accounts`, itself
idempotent). Opening the control accounts and system accounts (1010, 1020, 3010,
4010, …) is a one-time bootstrap from the [chart](../accounting/chart-of-accounts.md).

## 3. Idempotency keys from the legacy transaction id

The key is **derived deterministically** from the legacy id, e.g.

```
Idempotency-Key: legacy:<ledger-name>:<legacy-txn-id>
```

This is the linchpin of the whole migration (ADR-0036 §3):

- **Retries are safe.** The worker can resend any intent; Mezgeb returns the
  first result and never posts twice.
- **Replay and live traffic agree.** A transaction backfilled from history
  (3.14) and the same transaction dual-written live carry the *same* key, so
  overlap between backfill and the live window cannot double-post. This is why
  backfill and dual-write may run at the same time without a write freeze.

The key is stored on the intent row so a crash mid-send cannot pick a different
key on retry.

## 4. The retry worker

A background worker in the client:

1. Reads `pending` (and retriable `failed`) intents in insertion order.
2. `POST`s each to `/v1/operations/<template>` with its `Idempotency-Key`.
3. On `2xx` (including the idempotent replay of a prior success) marks it `sent`.
4. On a client error that will never succeed (a validation refusal) marks it
   `failed` and surfaces it — this is a mapping or data bug, not a transient
   fault, and must be looked at.
5. On a transient error (network, 5xx, 429) backs off and retries; the intent
   stays `pending`.

Because posting is idempotent, the worker needs only at-least-once delivery —
the simplest kind to build and operate.

## 5. The event consumer

A second worker consumes **`GET /v1/events?after=<cursor>`**:

- Persists its cursor; reads `WHERE id > cursor` in commit order; advances only
  after processing a page (ADR-0026 — the cursor cannot skip an event).
- Deduplicates on `event_id` (delivery is at-least-once).
- Uses each event to (a) **confirm** the matching intent actually committed —
  the authority that an entry exists is the event, not the `POST` response, so a
  lost response never means a lost or duplicated posting — and (b) drive the
  client's read models and its **reconciliation** against legacy.

Reconciliation is where dual-write earns its keep: during shadow mode the client
compares Mezgeb's per-account balances (derived from the events) against the
legacy ledger continuously, and against the legacy `cached_wallet_balance` per
wallet. Any divergence is a discrepancy to resolve before cutover (3.15–3.16).

## 6. Cutover plan, with rollback

Each phase is reversible until the last; the last is deliberately gated on the
shadow evidence. (ADR-0036 §6.)

| Phase | What happens | Source of record | Rollback |
|---|---|---|---|
| **1. Backfill** | Replay legacy history into Mezgeb through the mapping, keyed on legacy ids ([3.14](../roadmap/phase-3-scale-and-integration/14-historical-replay.md)). | Legacy | Truncate the Mezgeb dataset; legacy untouched. |
| **2. Shadow dual-write** | Turn on the intent table; new events post to Mezgeb too. Compare balances and events against legacy continuously ([3.15](../roadmap/phase-3-scale-and-integration/15-shadow-mode.md)). | Legacy | Stop the worker; drain or discard intents. |
| **3. Flip reads** | After sustained parity, reads move to Mezgeb; writes still dual-write for a hold-down period. | Mezgeb (reads) | Point reads back at legacy — both ledgers still live and equal. |
| **4. Decommission legacy writes** | After the hold-down, stop writing to legacy ([3.16](../roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md)). | Mezgeb | A planned operation, no longer free — which is why it is last and gated. |

## 7. What is explicitly out of scope here

- **Backfill mechanics** — the replay tool, ordering of historical entries, and
  the opening balance — are step 3.14.
- **The shadow comparison harness and discrepancy process** are steps 3.15–3.16.
- **The two open mapping questions** (customer compensation has no template;
  service fees are reserved) are resolved in [account-mapping.md](account-mapping.md#gaps-and-mismatches),
  gated on the production-data review.
