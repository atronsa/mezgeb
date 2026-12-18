-- outbox (step 3.06, ADR-0026). Documented in docs/db-schema.md.
--
-- A client-facing event is written here in the posting transaction, during the
-- hash-chain append while the "entries" chain head is held FOR UPDATE
-- (crates/engine/src/tamper.rs). Because that lock is held until commit
-- (INV-11), the IDENTITY id is assigned in chain-append order, which is commit
-- order, so a reader doing WHERE id > cursor ORDER BY id can never skip a
-- late-committing lower id. The id is the delivery cursor.
--
-- One row per committed entry: the event exists if and only if its entry did,
-- because both commit in the same transaction. event_id is a stable identifier
-- for at-least-once consumers to deduplicate on; chain_position ties the event
-- to entry_chain for an audit cross-check; account_ids are the accounts the
-- entry touched, for the per-account filter.

CREATE TABLE outbox (
    id             BIGINT      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    event_id       UUID        NOT NULL UNIQUE,
    event_type     TEXT        NOT NULL,
    entry_id       UUID        NOT NULL REFERENCES entry_ids (id),
    chain_position BIGINT      NOT NULL,
    account_ids    UUID[]      NOT NULL,
    payload        JSONB       NOT NULL,
    recorded_at    TIMESTAMPTZ NOT NULL
);

-- The per-account filter (GET /v1/events?account=...) finds events touching one
-- account without scanning the stream.
CREATE INDEX outbox_account_ids ON outbox USING gin (account_ids);

-- An event never changes once written; a retention job (step 3.06) may delete
-- old ones, but the service's role cannot update them (as for entry_ids).
CREATE TRIGGER outbox_append_only
    BEFORE UPDATE ON outbox
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();

GRANT SELECT, INSERT ON outbox TO mezgeb_app;
GRANT SELECT ON outbox TO mezgeb_readonly, mezgeb_verifier;
