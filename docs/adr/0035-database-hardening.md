# 0035. Database hardening: TLS-only SCRAM connections with a least-reach pg_hba, a non-superuser app role that cannot change the schema, and app-level audit (pgaudit deferred)

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-21 |
| Answers | Roadmap [3.12](../roadmap/phase-3-scale-and-integration/12-secrets-and-key-management.md) (DB hardening, Postgres TLS/`scram-sha-256`/`pg_hba`/no-superuser/pgaudit, role-grant review, network exposure); [ADR-0001](0001-separate-service-own-database.md) (separate database, unreachable from client networks); [ADR-0017](0017-authentication-and-authorization.md) (roles, least privilege); [ADR-0018](0018-tamper-evidence.md) (append-only history, triggers, INV-9); threat model [TM-08](../threat-model.md), [TM-11](../threat-model.md) |
| Implemented in | 3.12 (sample [`deploy/postgres/postgresql.conf`](../../deploy/postgres/postgresql.conf) and [`pg_hba.conf`](../../deploy/postgres/pg_hba.conf); the role-grant review below; the grant-guard tests `crates/engine/tests/grants.rs`); the hardened config is applied on the staging/reference environment |

## Context

The second loss the roadmap names (§2) is blunt: "leaked DB credentials bypass
the API entirely." Everything the service enforces — balancing, authorization,
idempotency, rate limits — lives above the database. A connection *to* the
database with the wrong privileges, or from the wrong place, skips all of it.
The threat model calls this [TM-08](../threat-model.md) (connect directly to
change balances) and [TM-11](../threat-model.md) (edit or delete journal rows to
hide a theft).

Three layers already stand between an attacker and that:

- the database is a **separate service with its own credentials, unreachable
  from client networks** ([ADR-0001](0001-separate-service-own-database.md));
- history is **append-only, enforced by triggers** for everyone, superuser
  included, and by role privileges ([ADR-0018](0018-tamper-evidence.md), INV-9);
- the service connects as **`mezgeb_app`, a narrowly-granted non-superuser role**
  ([ADR-0017](0017-authentication-and-authorization.md)).

This step hardens the connection itself and **writes down** the privilege model
so it can be checked, rather than inventing a new one. The hardened
`postgresql.conf`/`pg_hba.conf` are **samples** applied on a real server; the
local `compose.yaml` keeps running a plain container, so development is
unchanged. The privilege model is then **proven** by tests (slice 4,
`grants.rs`): the app role cannot `ALTER`, `TRUNCATE` or disable a trigger.

## Decision

### 1. TLS required for every remote connection

`ssl = on`, and `pg_hba.conf` uses `hostssl` for every remote rule, so a plain
(non-TLS) connection matches no rule and falls through to the default reject.
The service, the operator tools, and anyone else reach the database only over
TLS; credentials and data never cross the network in the clear. Minimum protocol
is TLS 1.2 (prefer 1.3).

### 2. SCRAM passwords, never md5 or trust

`password_encryption = scram-sha-256`, so every password is stored and
challenged as SCRAM; `pg_hba.conf` uses `scram-sha-256` everywhere and **no
`trust`, no `md5`, no `peer`** for a remote role. md5 hashes are offline-crackable
from a dump; `trust` would authenticate on network position alone.

### 3. Least-reach `pg_hba`: each role only from where it belongs, default deny

Rules are least-reach and ordered, first match wins:

- the **service** roles (`mezgeb_app`, `mezgeb_readonly`) connect only from the
  **application subnet**;
- the **operator** roles (`mezgeb_owner` for migrations, `mezgeb_admin` for
  client/key admin, `mezgeb_verifier` for verification) only from the
  **operator subnet**;
- a final rule **rejects everything else**, both IPv4 and IPv6, including any
  non-TLS attempt and the superuser from anywhere.

Combined with [ADR-0001](0001-separate-service-own-database.md) (the database is
not routable from client networks), a stolen `mezgeb_app` password is useless
from outside the application subnet.

### 4. The app role is not a superuser and cannot change the schema or data shape

`mezgeb_app` is created with **no** `SUPERUSER`, `CREATEDB` or `CREATEROLE`
attribute (`db/init/01-roles.sql`). It holds only the grants the migrations give
it, and those are deliberately narrow:

- **SELECT** on the tables it works with;
- **INSERT** on the append-only history and lifecycle tables;
- **column-scoped `UPDATE`** only — never a bare `UPDATE` — on exactly the
  mutable fields (cached account totals and status, hold/period/voucher/batch
  lifecycle status, chain-head position/hash);
- **DELETE** only on `access_tokens` (its own short-lived tokens);
- **no** `ALTER`, `CREATE`, `DROP`, `TRUNCATE`; **no** ability to create a
  credential (only `mezgeb_admin` inserts into `clients`/`client_credentials`,
  so a compromised service cannot mint itself access — [ADR-0017](0017-authentication-and-authorization.md)).

Because the grant is column-scoped, the app role cannot even write the immutable
columns of a row it may update (it cannot change an account's id or currency,
only its totals and status). It cannot disable the append-only triggers:
dropping or disabling a trigger requires ownership of the table, which only
`mezgeb_owner` has. §5 is the test that this holds.

### 5. The role-grant review

Every role's reach, reviewed:

| Role | Can | Cannot | Used by |
|---|---|---|---|
| **`mezgeb_app`** | SELECT its working tables; INSERT history and lifecycle rows; column-scoped UPDATE of mutable fields; DELETE its own `access_tokens` | Any DDL, `TRUNCATE`, bare `UPDATE`, `DELETE` on history, create a credential, disable a trigger | The running service |
| **`mezgeb_readonly`** | SELECT across reporting, audit and ledger tables | Any write at all | Reports, reconciliation, the `/metrics` financial scrape |
| **`mezgeb_verifier`** | SELECT the ledger; INSERT verification runs/checkpoints and recon rows | Change ledger rows; any DDL | `mezgeb-cli verify`, reconciliation |
| **`mezgeb_admin`** | Client/credential lifecycle (INSERT clients/credentials, column-scoped UPDATE of status/revocation, DELETE `access_tokens`); offline settings/tiers; INSERT audit events; **revoke keys** (the owner-only key `UPDATE` of ADR-0034 is run as owner) | Post or change ledger entries; any DDL | `mezgeb-cli client`, operator admin |
| **`mezgeb_owner`** | Own the schema; run migrations (the only role that may DDL) | — (offline/deploy-time only) | Migrations at deploy time; **never the running service** |

No service role holds a bare `UPDATE`, any `DELETE` on history, or any DDL. The
only DDL-capable role, `mezgeb_owner`, is never used by the running service — it
runs migrations and then is idle.

### 6. pgaudit is deferred; audit is at the application layer plus Postgres logging

Mezgeb already records a business-level **audit trail** (`audit_events`,
append-only and hash-chained — [ADR-0018](0018-tamper-evidence.md)) of every
sensitive action, and the hardened `postgresql.conf` logs **connections,
disconnections, all DDL, and slow statements**. Full statement-level **pgaudit**
(auditing every DML at the database) is **deferred**: it is a heavy extension
whose output largely duplicates what the append-only history and the app audit
already provide, for a single-service database. The trigger to adopt it is a
regulator or partner-bank requirement for database-layer DML audit independent of
the application.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **TLS-only SCRAM + least-reach `pg_hba` + non-superuser column-scoped app role + app-level audit; pgaudit deferred** | Hardens the connection and writes down a privilege model that is then tested; reuses the append-only/trigger/role work already in place; no development friction (samples, not the dev container) | The hardened config is only exercised where it is applied (staging/reference), so the full drill is parked; app-level audit is not independent of the application |
| Trust the app role with broader `UPDATE`/DDL for convenience | Fewer migrations when a column becomes mutable | A compromised service could rewrite history or the schema — exactly TM-08/TM-11; column-scoped grants are the defense |
| `md5` auth / allow non-TLS on a "trusted" network | Simpler clients | md5 is offline-crackable from a dump; "trusted network" authenticates on position alone — one misconfigured route and the ledger is open |
| Enable pgaudit now | Database-layer DML audit, regulator-ready | Heavy, noisy, and duplicates the append-only history and app audit for one service; adopt when a requirement names it |
| A single superuser-ish role for app and admin | One credential to manage | Collapses the maker/checker separation (a compromised service could mint its own credential); defeats ADR-0017 |

## Consequences

**Positive:** a stolen app credential is useless without TLS and without being on
the application subnet, and even used it cannot run DDL, `TRUNCATE`, bare
`UPDATE`, `DELETE` on history, or mint a credential — and §5's claims are tested,
not asserted. The privilege model is now written down and checkable. TM-08 and
TM-11 gain their DB-layer response to go with the existing trigger/chain
defenses.

**Negative:** making a new column mutable means a new column-scoped grant in a
migration (deliberate friction); the hardened config is only fully exercised
where it is applied, so the connection-hardening drill is parked on the
staging/reference environment; and app-level audit is not independent of the
application, which is why pgaudit stays a named, triggered option rather than a
"no."

**Makes out of date:** sample `deploy/postgres/postgresql.conf` and `pg_hba.conf`
appear; the role-grant model is recorded here and enforced by
`crates/engine/tests/grants.rs`; and `db/init/*.sql` keeps the development
defaults clearly marked as local-only, with production passwords coming from the
secrets manager ([ADR-0034](0034-secrets-and-key-management.md),
[docs/security/secrets.md](../security/secrets.md)).
