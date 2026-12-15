-- Re-point every foreign key back to journal_entries(id), restore the
-- idempotency composite key, and drop the registry.

ALTER TABLE idempotency_records
    DROP CONSTRAINT idempotency_records_entry_fk,
    ADD CONSTRAINT idempotency_records_entry_fk
        FOREIGN KEY (entry_id, client_id, idempotency_key)
        REFERENCES journal_entries (id, client_id, idempotency_key)
        DEFERRABLE INITIALLY DEFERRED;

ALTER TABLE journal_entries
    DROP CONSTRAINT journal_entries_reverses_entry_id_fkey,
    ADD CONSTRAINT journal_entries_reverses_entry_id_fkey
        FOREIGN KEY (reverses_entry_id) REFERENCES journal_entries (id);
ALTER TABLE journal_entries
    DROP CONSTRAINT journal_entries_refunds_entry_id_fkey,
    ADD CONSTRAINT journal_entries_refunds_entry_id_fkey
        FOREIGN KEY (refunds_entry_id) REFERENCES journal_entries (id);

ALTER TABLE vouchers
    DROP CONSTRAINT vouchers_return_entry_id_fkey,
    ADD CONSTRAINT vouchers_return_entry_id_fkey
        FOREIGN KEY (return_entry_id) REFERENCES journal_entries (id);
ALTER TABLE vouchers
    DROP CONSTRAINT vouchers_entry_id_fkey,
    ADD CONSTRAINT vouchers_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);
ALTER TABLE reversal_claims
    DROP CONSTRAINT reversal_claims_reverses_entry_id_fkey,
    ADD CONSTRAINT reversal_claims_reverses_entry_id_fkey
        FOREIGN KEY (reverses_entry_id) REFERENCES journal_entries (id);
ALTER TABLE reversal_claims
    DROP CONSTRAINT reversal_claims_entry_id_fkey,
    ADD CONSTRAINT reversal_claims_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);
ALTER TABLE refund_tallies
    DROP CONSTRAINT refund_tallies_entry_id_fkey,
    ADD CONSTRAINT refund_tallies_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);
ALTER TABLE recon_items
    DROP CONSTRAINT recon_items_matched_entry_id_fkey,
    ADD CONSTRAINT recon_items_matched_entry_id_fkey
        FOREIGN KEY (matched_entry_id) REFERENCES journal_entries (id);
ALTER TABLE recon_breaks
    DROP CONSTRAINT recon_breaks_resolution_entry_id_fkey,
    ADD CONSTRAINT recon_breaks_resolution_entry_id_fkey
        FOREIGN KEY (resolution_entry_id) REFERENCES journal_entries (id);
ALTER TABLE recon_breaks
    DROP CONSTRAINT recon_breaks_entry_id_fkey,
    ADD CONSTRAINT recon_breaks_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);
ALTER TABLE offline_shortfalls
    DROP CONSTRAINT offline_shortfalls_repaid_entry_id_fkey,
    ADD CONSTRAINT offline_shortfalls_repaid_entry_id_fkey
        FOREIGN KEY (repaid_entry_id) REFERENCES journal_entries (id);
ALTER TABLE offline_shortfalls
    DROP CONSTRAINT offline_shortfalls_entry_id_fkey,
    ADD CONSTRAINT offline_shortfalls_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);
ALTER TABLE offline_receipts
    DROP CONSTRAINT offline_receipts_entry_id_fkey,
    ADD CONSTRAINT offline_receipts_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);
ALTER TABLE offline_dispute_payments
    DROP CONSTRAINT offline_dispute_payments_entry_id_fkey,
    ADD CONSTRAINT offline_dispute_payments_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);
ALTER TABLE holds
    DROP CONSTRAINT holds_place_entry_id_fkey,
    ADD CONSTRAINT holds_place_entry_id_fkey
        FOREIGN KEY (place_entry_id) REFERENCES journal_entries (id);
ALTER TABLE holds
    DROP CONSTRAINT holds_close_entry_id_fkey,
    ADD CONSTRAINT holds_close_entry_id_fkey
        FOREIGN KEY (close_entry_id) REFERENCES journal_entries (id);
ALTER TABLE entry_chain
    DROP CONSTRAINT entry_chain_entry_id_fkey,
    ADD CONSTRAINT entry_chain_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);
ALTER TABLE adjustment_requests
    DROP CONSTRAINT adjustment_requests_entry_id_fkey,
    ADD CONSTRAINT adjustment_requests_entry_id_fkey
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);

ALTER TABLE journal_entries DROP CONSTRAINT journal_entries_id_registered;
DROP TRIGGER journal_entries_register ON journal_entries;
DROP FUNCTION mezgeb_register_entry_id();
DROP TABLE entry_ids;
