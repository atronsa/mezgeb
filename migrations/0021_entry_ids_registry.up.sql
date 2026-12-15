-- entry_ids registry (step 3.04, ADR-0024 addendum). Documented in
-- docs/db-schema.md.
--
-- Monthly range partitioning changes journal_entries' primary key to
-- (id, recorded_time), which no foreign key to journal_entries(id) can
-- reference. Twenty such keys exist. Rather than drop them and lean on the
-- verifier, this adds a small non-partitioned anchor table, entry_ids, and
-- re-points every foreign key at it. A BEFORE INSERT trigger on journal_entries
-- registers each id, so the registry stays in step by construction with no
-- engine or test change, and journal_entries.id references the registry so no
-- entry can exist without its anchor. Re-pointing now -- before the tables are
-- partitioned -- leaves journal_entries with no incoming external foreign key,
-- so the later conversion is a clean swap. No referential integrity is lost; it
-- moves to the registry.

CREATE TABLE entry_ids (
    id UUID PRIMARY KEY
);

-- Keep the registry in step with journal_entries automatically.
CREATE FUNCTION mezgeb_register_entry_id() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO entry_ids (id) VALUES (NEW.id) ON CONFLICT DO NOTHING;
    RETURN NEW;
END
$$;

CREATE TRIGGER journal_entries_register
    BEFORE INSERT ON journal_entries
    FOR EACH ROW EXECUTE FUNCTION mezgeb_register_entry_id();

-- A registry row never changes; a retention job may delete ones whose entry is
-- gone, the service's role cannot (as for idempotency_records).
CREATE TRIGGER entry_ids_append_only
    BEFORE UPDATE ON entry_ids
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();

-- Backfill from existing entries.
INSERT INTO entry_ids (id) SELECT id FROM journal_entries;

-- journal_entries anchors into the registry (the trigger populates it first).
ALTER TABLE journal_entries
    ADD CONSTRAINT journal_entries_id_registered
    FOREIGN KEY (id) REFERENCES entry_ids (id) DEFERRABLE INITIALLY DEFERRED;

-- Re-point every foreign key from journal_entries(id) to entry_ids(id), keeping
-- each constraint's name so the schema stays recognisable. The child key
-- journal_lines.entry_id stays on journal_entries -- it becomes the composite
-- (entry_id, recorded_time) key when the tables are partitioned.
ALTER TABLE adjustment_requests
    DROP CONSTRAINT adjustment_requests_entry_id_fkey,
    ADD CONSTRAINT adjustment_requests_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id);
ALTER TABLE entry_chain
    DROP CONSTRAINT entry_chain_entry_id_fkey,
    ADD CONSTRAINT entry_chain_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id);
ALTER TABLE holds
    DROP CONSTRAINT holds_close_entry_id_fkey,
    ADD CONSTRAINT holds_close_entry_id_fkey
        FOREIGN KEY (close_entry_id) REFERENCES entry_ids (id);
ALTER TABLE holds
    DROP CONSTRAINT holds_place_entry_id_fkey,
    ADD CONSTRAINT holds_place_entry_id_fkey
        FOREIGN KEY (place_entry_id) REFERENCES entry_ids (id);
ALTER TABLE offline_dispute_payments
    DROP CONSTRAINT offline_dispute_payments_entry_id_fkey,
    ADD CONSTRAINT offline_dispute_payments_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id);
ALTER TABLE offline_receipts
    DROP CONSTRAINT offline_receipts_entry_id_fkey,
    ADD CONSTRAINT offline_receipts_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id);
ALTER TABLE offline_shortfalls
    DROP CONSTRAINT offline_shortfalls_entry_id_fkey,
    ADD CONSTRAINT offline_shortfalls_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id);
ALTER TABLE offline_shortfalls
    DROP CONSTRAINT offline_shortfalls_repaid_entry_id_fkey,
    ADD CONSTRAINT offline_shortfalls_repaid_entry_id_fkey
        FOREIGN KEY (repaid_entry_id) REFERENCES entry_ids (id);
ALTER TABLE recon_breaks
    DROP CONSTRAINT recon_breaks_entry_id_fkey,
    ADD CONSTRAINT recon_breaks_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id);
ALTER TABLE recon_breaks
    DROP CONSTRAINT recon_breaks_resolution_entry_id_fkey,
    ADD CONSTRAINT recon_breaks_resolution_entry_id_fkey
        FOREIGN KEY (resolution_entry_id) REFERENCES entry_ids (id);
ALTER TABLE recon_items
    DROP CONSTRAINT recon_items_matched_entry_id_fkey,
    ADD CONSTRAINT recon_items_matched_entry_id_fkey
        FOREIGN KEY (matched_entry_id) REFERENCES entry_ids (id);
ALTER TABLE refund_tallies
    DROP CONSTRAINT refund_tallies_entry_id_fkey,
    ADD CONSTRAINT refund_tallies_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id);
ALTER TABLE reversal_claims
    DROP CONSTRAINT reversal_claims_entry_id_fkey,
    ADD CONSTRAINT reversal_claims_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id);
ALTER TABLE reversal_claims
    DROP CONSTRAINT reversal_claims_reverses_entry_id_fkey,
    ADD CONSTRAINT reversal_claims_reverses_entry_id_fkey
        FOREIGN KEY (reverses_entry_id) REFERENCES entry_ids (id);
ALTER TABLE vouchers
    DROP CONSTRAINT vouchers_entry_id_fkey,
    ADD CONSTRAINT vouchers_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id);
ALTER TABLE vouchers
    DROP CONSTRAINT vouchers_return_entry_id_fkey,
    ADD CONSTRAINT vouchers_return_entry_id_fkey
        FOREIGN KEY (return_entry_id) REFERENCES entry_ids (id);

-- The two self-references on journal_entries.
ALTER TABLE journal_entries
    DROP CONSTRAINT journal_entries_refunds_entry_id_fkey,
    ADD CONSTRAINT journal_entries_refunds_entry_id_fkey
        FOREIGN KEY (refunds_entry_id) REFERENCES entry_ids (id);
ALTER TABLE journal_entries
    DROP CONSTRAINT journal_entries_reverses_entry_id_fkey,
    ADD CONSTRAINT journal_entries_reverses_entry_id_fkey
        FOREIGN KEY (reverses_entry_id) REFERENCES entry_ids (id);

-- The idempotency record's composite key to journal_entries cannot point at the
-- partitioned table; it becomes a simple deferred key to the registry (the
-- record is claimed before the entry exists). That the record and entry agree on
-- client and key is enforced by the engine and re-checked by the verifier.
ALTER TABLE idempotency_records
    DROP CONSTRAINT idempotency_records_entry_fk,
    ADD CONSTRAINT idempotency_records_entry_fk
        FOREIGN KEY (entry_id) REFERENCES entry_ids (id) DEFERRABLE INITIALLY DEFERRED;

GRANT SELECT, INSERT ON entry_ids TO mezgeb_app;
GRANT SELECT ON entry_ids TO mezgeb_readonly, mezgeb_verifier;
