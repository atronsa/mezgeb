-- Partition journal_entries and journal_lines by month (step 3.04, ADR-0024 and
-- its addendum). Documented in docs/db-schema.md.
--
-- The entry_ids registry (0021) re-pointed every incoming foreign key off
-- journal_entries(id), so the only key into it now is the child key from
-- journal_lines -- which becomes the co-partitioned composite
-- (entry_id, recorded_time) -> journal_entries (id, recorded_time). That leaves
-- a clean swap, the same shape as audit_events (0020): rename the old table
-- aside, clone its columns/defaults/checks/identity into a RANGE-partitioned
-- table with LIKE, create the months' partitions, copy the rows (preserving the
-- identity values), drop the old table, then add the primary key, indexes,
-- foreign keys and triggers. The partition key recorded_time joins each primary
-- key.
--
-- Global uniqueness that cannot ride on a partitioned table moves to its proven
-- guard, so these per-table UNIQUE constraints are not recreated:
--   sequence              -> the GENERATED ALWAYS AS IDENTITY generator
--   (client_id, idem_key) -> idempotency_records (INV-13)
--   reverses_entry_id     -> reversal_claims (INV-14)
--   (id, client, idem_key)-> backed the dropped composite FK; no longer needed
-- Plain (non-unique) indexes replace them where reads need one.

-- Detach the child so the parent can be rebuilt.
ALTER TABLE journal_lines DROP CONSTRAINT journal_lines_entry_id_fkey;

-- ------------------------------------------------------------------ entries --
ALTER TABLE journal_entries RENAME TO journal_entries_old;

CREATE TABLE journal_entries (
    LIKE journal_entries_old
        INCLUDING DEFAULTS INCLUDING CONSTRAINTS INCLUDING IDENTITY
) PARTITION BY RANGE (recorded_time);

DO $$
DECLARE m timestamptz;
BEGIN
    FOR m IN SELECT DISTINCT date_trunc('month', recorded_time) FROM journal_entries_old LOOP
        PERFORM mezgeb_ensure_month_partition('journal_entries', m);
    END LOOP;
    PERFORM mezgeb_ensure_month_partition('journal_entries', date_trunc('month', now()) - interval '1 month');
    PERFORM mezgeb_ensure_partitions_ahead('journal_entries', 3);
END $$;

INSERT INTO journal_entries OVERRIDING SYSTEM VALUE SELECT * FROM journal_entries_old;

DROP TABLE journal_entries_old;

-- Continue the identity past the copied sequences.
DO $$
DECLARE mx bigint;
BEGIN
    SELECT max(sequence) INTO mx FROM journal_entries;
    IF mx IS NOT NULL THEN
        PERFORM setval(pg_get_serial_sequence('journal_entries', 'sequence'), mx);
    END IF;
END $$;

ALTER TABLE journal_entries ADD CONSTRAINT journal_entries_pkey PRIMARY KEY (id, recorded_time);

CREATE INDEX journal_entries_recorded_time_idx ON journal_entries (recorded_time, sequence);
CREATE INDEX journal_entries_sequence_idx ON journal_entries (sequence);
CREATE INDEX journal_entries_reverses_idx ON journal_entries (reverses_entry_id)
    WHERE reverses_entry_id IS NOT NULL;
CREATE INDEX journal_entries_refunds_idx ON journal_entries (refunds_entry_id)
    WHERE refunds_entry_id IS NOT NULL;
CREATE INDEX journal_entries_period_idx ON journal_entries (period_id);

ALTER TABLE journal_entries
    ADD CONSTRAINT journal_entries_id_registered
        FOREIGN KEY (id) REFERENCES entry_ids (id) DEFERRABLE INITIALLY DEFERRED,
    ADD CONSTRAINT journal_entries_period_id_fkey
        FOREIGN KEY (period_id) REFERENCES periods (id),
    ADD CONSTRAINT journal_entries_reason_fk
        FOREIGN KEY (reason_code, kind) REFERENCES reason_codes (code, entry_kind),
    ADD CONSTRAINT journal_entries_refunds_entry_id_fkey
        FOREIGN KEY (refunds_entry_id) REFERENCES entry_ids (id),
    ADD CONSTRAINT journal_entries_reverses_entry_id_fkey
        FOREIGN KEY (reverses_entry_id) REFERENCES entry_ids (id);

CREATE TRIGGER journal_entries_register
    BEFORE INSERT ON journal_entries
    FOR EACH ROW EXECUTE FUNCTION mezgeb_register_entry_id();
CREATE TRIGGER journal_entries_reversal_target
    BEFORE INSERT ON journal_entries
    FOR EACH ROW WHEN (new.reverses_entry_id IS NOT NULL)
    EXECUTE FUNCTION mezgeb_check_reversal_target();
CREATE TRIGGER journal_entries_append_only
    BEFORE DELETE OR UPDATE ON journal_entries
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();
CREATE TRIGGER journal_entries_no_truncate
    BEFORE TRUNCATE ON journal_entries
    FOR EACH STATEMENT EXECUTE FUNCTION mezgeb_reject_change();
CREATE TRIGGER journal_entries_period_open
    AFTER INSERT ON journal_entries
    FOR EACH ROW EXECUTE FUNCTION mezgeb_check_period_open();
CREATE CONSTRAINT TRIGGER journal_entries_balanced
    AFTER INSERT ON journal_entries
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION mezgeb_check_entry_balanced();
CREATE CONSTRAINT TRIGGER journal_entries_period_open_at_commit
    AFTER INSERT ON journal_entries
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION mezgeb_check_period_open();
CREATE CONSTRAINT TRIGGER journal_entries_refund_rules
    AFTER INSERT ON journal_entries
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION mezgeb_check_refund();
CREATE CONSTRAINT TRIGGER journal_entries_reversal_mirror
    AFTER INSERT ON journal_entries
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (new.reverses_entry_id IS NOT NULL)
    EXECUTE FUNCTION mezgeb_check_reversal_mirror();

GRANT SELECT ON journal_entries TO mezgeb_app, mezgeb_readonly, mezgeb_verifier;
GRANT INSERT ON journal_entries TO mezgeb_app;

-- -------------------------------------------------------------------- lines --
ALTER TABLE journal_lines RENAME TO journal_lines_old;

CREATE TABLE journal_lines (
    LIKE journal_lines_old
        INCLUDING DEFAULTS INCLUDING CONSTRAINTS INCLUDING IDENTITY
) PARTITION BY RANGE (recorded_time);

DO $$
DECLARE m timestamptz;
BEGIN
    FOR m IN SELECT DISTINCT date_trunc('month', recorded_time) FROM journal_lines_old LOOP
        PERFORM mezgeb_ensure_month_partition('journal_lines', m);
    END LOOP;
    PERFORM mezgeb_ensure_month_partition('journal_lines', date_trunc('month', now()) - interval '1 month');
    PERFORM mezgeb_ensure_partitions_ahead('journal_lines', 3);
END $$;

INSERT INTO journal_lines SELECT * FROM journal_lines_old;

DROP TABLE journal_lines_old;

ALTER TABLE journal_lines
    ADD CONSTRAINT journal_lines_pkey PRIMARY KEY (entry_id, line_no, recorded_time);

CREATE INDEX journal_lines_account_idx ON journal_lines (account_id);
CREATE INDEX journal_lines_account_seq_idx
    ON journal_lines (account_id, entry_seq, line_no)
    INCLUDE (side, amount, debits_after, credits_after);

ALTER TABLE journal_lines
    ADD CONSTRAINT journal_lines_currency_fkey
        FOREIGN KEY (currency) REFERENCES currencies (code),
    ADD CONSTRAINT journal_lines_account_currency_fk
        FOREIGN KEY (account_id, currency) REFERENCES accounts (id, currency),
    ADD CONSTRAINT journal_lines_entry_id_fkey
        FOREIGN KEY (entry_id, recorded_time)
        REFERENCES journal_entries (id, recorded_time);

CREATE TRIGGER journal_lines_account_open
    BEFORE INSERT ON journal_lines
    FOR EACH ROW EXECUTE FUNCTION mezgeb_check_line_account_open();
CREATE TRIGGER journal_lines_append_only
    BEFORE DELETE OR UPDATE ON journal_lines
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();
CREATE TRIGGER journal_lines_no_truncate
    BEFORE TRUNCATE ON journal_lines
    FOR EACH STATEMENT EXECUTE FUNCTION mezgeb_reject_change();
CREATE TRIGGER journal_lines_period_open
    AFTER INSERT ON journal_lines
    FOR EACH ROW EXECUTE FUNCTION mezgeb_check_period_open();
CREATE CONSTRAINT TRIGGER journal_lines_balanced
    AFTER INSERT ON journal_lines
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION mezgeb_check_entry_balanced();

GRANT SELECT ON journal_lines TO mezgeb_app, mezgeb_readonly, mezgeb_verifier;
GRANT INSERT ON journal_lines TO mezgeb_app;
