-- Reverse the conversion: rebuild audit_events as a plain (non-partitioned)
-- table, so the schema matches its pre-0020 shape and 0010's down can drop it.

ALTER TABLE audit_events RENAME TO audit_events_part;
ALTER INDEX audit_events_pkey RENAME TO audit_events_part_pkey;
ALTER INDEX audit_events_client RENAME TO audit_events_part_client;
ALTER TRIGGER audit_events_no_change ON audit_events_part RENAME TO audit_events_part_no_change;

CREATE TABLE audit_events (
    position   BIGINT      PRIMARY KEY CHECK (position > 0),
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
    hash       BYTEA       NOT NULL CHECK (length(hash) = 32)
);

INSERT INTO audit_events
    (position, at, client_id, actor, action, target, request_id, outcome, details, prev_hash, hash)
SELECT position, at, client_id, actor, action, target, request_id, outcome, details, prev_hash, hash
  FROM audit_events_part;

DROP TABLE audit_events_part;

CREATE INDEX audit_events_client ON audit_events (client_id, position);

CREATE TRIGGER audit_events_no_change
    BEFORE UPDATE OR DELETE ON audit_events
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();

GRANT SELECT, INSERT ON audit_events TO mezgeb_app, mezgeb_admin;
GRANT SELECT ON audit_events TO mezgeb_readonly, mezgeb_verifier;
