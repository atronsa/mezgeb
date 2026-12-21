# PostgreSQL hardening

[Deploy](../../docs/runbooks/deploy.md) · Decision: [ADR-0035](../../docs/adr/0035-database-hardening.md) · Step: [3.12](../../docs/roadmap/phase-3-scale-and-integration/12-secrets-and-key-management.md)

Sample production configuration that hardens the database behind the service
(ADR-0035). These files are **not** applied in local development — `compose.yaml`
runs a plain container — they are the baseline an operator applies to the real
server, with the placeholders filled in.

| File | What it sets |
|---|---|
| [postgresql.conf](postgresql.conf) | TLS on (`ssl`, cert/key paths), `password_encryption = scram-sha-256`, `listen_addresses` on the private interface only, and audit-friendly logging (connections, DDL, slow statements) |
| [pg_hba.conf](pg_hba.conf) | TLS-only (`hostssl`) SCRAM rules: service roles from the app subnet, operator roles from the operator subnet, default-deny for everything else |

## Applying

1. Provision a server TLS certificate and key, readable only by the `postgres`
   user, at the paths in `postgresql.conf` (or edit the paths).
2. Edit the placeholder networks (`10.0.0.0/24`, `10.0.1.0/24`) in `pg_hba.conf`
   to the real application and operator subnets.
3. Include `postgresql.conf` from the server's config (or drop it in `conf.d/`),
   install `pg_hba.conf`, then **restart** (`ssl` and `listen_addresses` need a
   restart; `pg_hba.conf` alone needs only `pg_ctl reload`).
4. Set every role's password to a secret from the manager
   ([docs/security/secrets.md](../../docs/security/secrets.md)); the development
   defaults in `db/init/*.sql` are never used in production.

## What enforces the rest

The app role being unable to `ALTER`, `TRUNCATE` or disable triggers is a
role-attribute and grant property set by `db/init/*.sql` and the migrations, not
by these files; it is proven by `crates/engine/tests/grants.rs`. The per-role
grant review is in [ADR-0035](../../docs/adr/0035-database-hardening.md).
