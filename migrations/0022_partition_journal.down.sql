-- Reverse the conversion: rebuild journal_entries and journal_lines as plain
-- (non-partitioned) tables in their pre-0022 shape, so 0021's down (and the
-- earlier downs) can act on them.

-- Restore the TG_TABLE_NAME form of the two shared trigger functions (safe once
-- the tables are plain again; see the up migration).
CREATE OR REPLACE FUNCTION mezgeb_check_entry_balanced() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    checked_id UUID;
    line_count INTEGER;
    unbalanced RECORD;
BEGIN
    IF TG_TABLE_NAME = 'journal_entries' THEN
        checked_id := NEW.id;
    ELSE
        checked_id := NEW.entry_id;
    END IF;

    SELECT count(*) INTO line_count FROM journal_lines WHERE entry_id = checked_id;
    IF line_count < 2 THEN
        RAISE EXCEPTION 'entry % has % line(s); at least 2 are required', checked_id, line_count
            USING ERRCODE = 'MZ002';
    END IF;

    SELECT currency,
           sum(amount) FILTER (WHERE side = 'debit')  AS debits,
           sum(amount) FILTER (WHERE side = 'credit') AS credits
      INTO unbalanced
      FROM journal_lines
     WHERE entry_id = checked_id
     GROUP BY currency
    HAVING coalesce(sum(amount) FILTER (WHERE side = 'debit'), 0)
        <> coalesce(sum(amount) FILTER (WHERE side = 'credit'), 0)
     LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'entry % is unbalanced in %: debits %, credits %',
            checked_id, unbalanced.currency,
            coalesce(unbalanced.debits, 0), coalesce(unbalanced.credits, 0)
            USING ERRCODE = 'MZ002';
    END IF;
    RETURN NULL;
END
$$;

CREATE OR REPLACE FUNCTION mezgeb_check_period_open() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    checked_id    UUID;
    period_status TEXT;
BEGIN
    IF TG_TABLE_NAME = 'journal_entries' THEN
        checked_id := NEW.id;
        SELECT status INTO period_status FROM periods WHERE id = NEW.period_id;
    ELSE
        checked_id := NEW.entry_id;
        SELECT p.status INTO period_status
          FROM journal_entries e JOIN periods p ON p.id = e.period_id
         WHERE e.id = NEW.entry_id;
        -- Entries from before periods existed have no period.
        IF NOT FOUND THEN
            RETURN NULL;
        END IF;
    END IF;
    IF period_status IS DISTINCT FROM 'open' THEN
        RAISE EXCEPTION 'entry % is in a period that is %, not open',
            checked_id, coalesce(period_status, 'missing')
            USING ERRCODE = 'MZ008';
    END IF;
    RETURN NULL;
END
$$;

ALTER TABLE journal_lines DROP CONSTRAINT journal_lines_entry_id_fkey;

-- ------------------------------------------------------------------ entries --
ALTER TABLE journal_entries RENAME TO journal_entries_part;

CREATE TABLE journal_entries (
    LIKE journal_entries_part
        INCLUDING DEFAULTS INCLUDING CONSTRAINTS INCLUDING IDENTITY
);

INSERT INTO journal_entries OVERRIDING SYSTEM VALUE SELECT * FROM journal_entries_part;

DROP TABLE journal_entries_part;

DO $$
DECLARE mx bigint;
BEGIN
    SELECT max(sequence) INTO mx FROM journal_entries;
    IF mx IS NOT NULL THEN
        PERFORM setval(pg_get_serial_sequence('journal_entries', 'sequence'), mx);
    END IF;
END $$;

ALTER TABLE journal_entries ADD CONSTRAINT journal_entries_pkey PRIMARY KEY (id);
ALTER TABLE journal_entries
    ADD CONSTRAINT journal_entries_sequence_key UNIQUE (sequence),
    ADD CONSTRAINT journal_entries_reverses_entry_id_key UNIQUE (reverses_entry_id),
    ADD CONSTRAINT journal_entries_idempotency_unique UNIQUE (client_id, idempotency_key),
    ADD CONSTRAINT journal_entries_id_client_key_unique UNIQUE (id, client_id, idempotency_key);

CREATE INDEX journal_entries_recorded_time_idx ON journal_entries (recorded_time, sequence);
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
ALTER TABLE journal_lines RENAME TO journal_lines_part;

CREATE TABLE journal_lines (
    LIKE journal_lines_part
        INCLUDING DEFAULTS INCLUDING CONSTRAINTS INCLUDING IDENTITY
);

INSERT INTO journal_lines SELECT * FROM journal_lines_part;

DROP TABLE journal_lines_part;

ALTER TABLE journal_lines ADD CONSTRAINT journal_lines_pkey PRIMARY KEY (entry_id, line_no);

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
        FOREIGN KEY (entry_id) REFERENCES journal_entries (id);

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
