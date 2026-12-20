# 0029. Multi-tenancy is deferred; client-id scoping already isolates clients within one schema

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-20 |
| Answers | Roadmap [3.08](../roadmap/phase-3-scale-and-integration/08-multi-currency-and-multi-tenant.md); [ADR-0001](0001-separate-service-own-database.md) (one service, one database); [ADR-0017](0017-authentication-and-authorization.md) (a client touches only its own accounts); [2.08](../roadmap/phase-2-operations-and-security/08-authentication-and-authorization.md) |
| Implemented in | 3.08 (decision only); no code — the isolation already exists |

## Context

A platform (a *client*, in the ledger's terms) is the unit of tenancy. There are
three ways to isolate tenants, in rising order of cost and isolation: a **tenant
column** in shared tables, a **schema per tenant** in one database, and a
**database per tenant**. The question is which to build now.

The ledger already isolates clients at the row level, as a side effect of
decisions made for other reasons:

- **Every entry names its client**: `journal_entries.client_id`. Idempotency is
  per client: `UNIQUE (client_id, idempotency_key)`.
- **Every account names its opener**: `accounts.opened_by`, and who opened an
  account never changes (a guard trigger).
- **The API enforces ownership** ([ADR-0017](0017-authentication-and-authorization.md)):
  a client may bind and post to only the accounts it opened (`owns` /
  `bindable_account`), and it may read only its own entries and statements; another
  client's data is answered exactly as if it did not exist.

This is tenant isolation by a tenant key (`client_id` / `opened_by`) enforced in
the application, within one schema and one database ([ADR-0001](0001-separate-service-own-database.md)).

## Decision

**Multi-tenancy beyond client-id scoping is deferred.** The row-level scoping
above is the tenant boundary for now; schema-per-tenant and database-per-tenant
are not built.

The ledger tables already carry the tenant key, so stepping up does **not** migrate
history: the `client_id` column multi-tenancy would otherwise add is already there,
on every entry, and `opened_by` on every account.

### Build when

The triggers are about isolation that row-level scoping in a shared schema cannot
give — not about scale alone:

- **Schema per tenant** (same database, a schema and `search_path` per tenant) when
  a tenant needs its data physically separable for **per-tenant backup, restore,
  retention or export** that a shared schema makes clumsy, or when a contract
  requires a tenant's data to be **separately encryptable**.
- **Database per tenant** when a **data-residency** rule requires a tenant's data in
  a specific jurisdiction or on separate infrastructure, when a tenant is large
  enough that **noisy-neighbour** isolation of connections and I/O is needed, or
  when **blast-radius** or compliance requires that no shared instance hold two
  tenants.

Whichever step, `client_id` stays the in-schema boundary; the step adds a coarser
one around it.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Defer; rely on client-id scoping** | Isolation exists today at no new cost; no migration to step up (the tenant key is already on every row) | One schema, one blast radius; a per-tenant restore or a residency rule needs the deferred work |
| Schema per tenant now | Cleaner per-tenant backup/export | Operational cost (migrations and connections multiplied by tenants) against no present requirement |
| Database per tenant now | Strongest isolation | Highest operational cost; premature against [ADR-0001](0001-separate-service-own-database.md)'s single database |

## Consequences

**Positive:** tenants are isolated today by `client_id` and the authorization
matrix, with no new surface, and the tenant key is already on every row, so a
later step up does not migrate the ledger.

**Negative:** all tenants share one schema and one failure and maintenance domain;
a per-tenant restore, a separate-encryption contract or a residency rule cannot be
met without building the deferred isolation. The cost is contained by the named
triggers — each says exactly which step to take and why.

**Makes out of date:** nothing now. A future step-up supersedes this with an ADR on
schema- or database-per-tenant layout and routing.
