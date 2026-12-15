-- Partition audit_events by month (step 3.04, ADR-0024). Documented in
-- docs/db-schema.md.
--
-- audit_events is the simplest of the three tables to partition: no incoming
-- foreign keys, and no engine change -- inserts route by `at`, reads scan every
-- partition ordered by `position`. Its own hash chain (by position) and the
-- (client_id, position) index are unaffected; the PK gains the partition key as
-- (position, at).
--
-- Postgres cannot convert a table to partitioned in place, so the old table is
-- renamed aside (its index, primary-key index and trigger renamed too, to free
-- the canonical names), a new partitioned table is built, data is copied, and
-- the old table is dropped. The new partitions are named <parent>_YYYYMM by the
-- shared maintenance helper (0019), the same names the ops job will use.

ALTER TABLE audit_events RENAME TO audit_events_old;
ALTER INDEX audit_events_pkey RENAME TO audit_events_old_pkey;
ALTER INDEX audit_events_client RENAME TO audit_events_old_client;
ALTER TRIGGER audit_events_no_change ON audit_events_old RENAME TO audit_events_old_no_change;

CREATE TABLE audit_events (
    position   BIGINT      NOT NULL CHECK (position > 0),
    at         TIMESTAMPTZ NOT NULL,
    client_id  UUID,
    actor      TEXT        CHECK (length(actor) <= 128),
    action     TEXT        NOT NULL CHECK (
        action ~ '^[A-Z]{3,7} /[A-Za-z0-9_./{}-]{0,120}$' OR action ~ '^[a-z_.]{1,64}$'
    ),
    target     TEXT        CHECK (length(target) <= 256),
    request_id TEXT        CHECK (length(request_id) <= 64),
    outcome    TEXT        NOT NULL CHECK (outcome ~ '^[a-z_]{1,32}$'),
    details    TEXT        NOT NULL DEFAULT '{}' CHECK (length(details) <= 8192),
    prev_hash  BYTEA       NOT NULL CHECK (length(prev_hash) = 32),
    hash       BYTEA       NOT NULL CHECK (length(hash) = 32),
    -- INV-12 shape: the partition key must be in the primary key.
    PRIMARY KEY (position, at)
) PARTITION BY RANGE (at);

-- A partition for every month the existing rows fall in, plus last month, this
-- month and three ahead so new audit rows always have a home.
DO $$
DECLARE m timestamptz;
BEGIN
    FOR m IN SELECT DISTINCT date_trunc('month', at) FROM audit_events_old LOOP
        PERFORM mezgeb_ensure_month_partition('audit_events', m);
    END LOOP;
    PERFORM mezgeb_ensure_month_partition('audit_events', date_trunc('month', now()) - interval '1 month');
    PERFORM mezgeb_ensure_partitions_ahead('audit_events', 3);
END $$;

INSERT INTO audit_events
    (position, at, client_id, actor, action, target, request_id, outcome, details, prev_hash, hash)
SELECT position, at, client_id, actor, action, target, request_id, outcome, details, prev_hash, hash
  FROM audit_events_old;

DROP TABLE audit_events_old;

CREATE INDEX audit_events_client ON audit_events (client_id, position);

CREATE TRIGGER audit_events_no_change
    BEFORE UPDATE OR DELETE ON audit_events
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();

GRANT SELECT, INSERT ON audit_events TO mezgeb_app, mezgeb_admin;
GRANT SELECT ON audit_events TO mezgeb_readonly, mezgeb_verifier;
