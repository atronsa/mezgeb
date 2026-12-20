-- Let the service and read-only roles read the applied-migration history, so
-- the API's /readyz can report whether the schema is at the version the running
-- build expects (step 3.11, ADR-0033 §5).
--
-- _sqlx_migrations is sqlx's own bookkeeping table, owned by mezgeb_owner and
-- created before the first migration runs. This grant is read-only and takes no
-- lock on any ledger table.
GRANT SELECT ON _sqlx_migrations TO mezgeb_app, mezgeb_readonly;
