-- Reversal claims (step 3.04, ADR-0024). Documented in docs/db-schema.md.
--
-- INV-14 (an entry is reversed at most once) is enforced today by the UNIQUE on
-- journal_entries.reverses_entry_id. Monthly range partitioning (ADR-0024) will
-- demote that constraint to per-partition -- a partitioned table's unique keys
-- must all contain the partition key -- so the *global* guarantee moves here, to
-- a small non-partitioned table claimed in the posting transaction. This is the
-- same pattern idempotency_records already uses for INV-13.
--
-- Landed ahead of the partition conversion: while journal_entries is still
-- unpartitioned the two guards are redundant and always agree (the entry insert
-- rejects a duplicate reversal first), so behaviour is unchanged. Once the
-- inline constraint is per-partition, this table is the global guard.

CREATE TABLE reversal_claims (
    reverses_entry_id UUID        PRIMARY KEY REFERENCES journal_entries (id),
    entry_id          UUID        NOT NULL UNIQUE REFERENCES journal_entries (id),
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT reversal_claims_not_self CHECK (reverses_entry_id <> entry_id)
);

-- Backfill existing reversals, one claim each.
INSERT INTO reversal_claims (reverses_entry_id, entry_id)
SELECT reverses_entry_id, id FROM journal_entries WHERE reverses_entry_id IS NOT NULL;

-- A claim never changes. Old claims may be deleted by a retention job; the
-- service's role cannot (INV-9 shape, as for idempotency_records).
CREATE TRIGGER reversal_claims_append_only
    BEFORE UPDATE ON reversal_claims
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();

GRANT SELECT, INSERT ON reversal_claims TO mezgeb_app;
GRANT SELECT ON reversal_claims TO mezgeb_readonly, mezgeb_verifier;
