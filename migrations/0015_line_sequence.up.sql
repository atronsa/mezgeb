-- Line sequence denormalisation (step 3.02, move #1). Documented in
-- docs/perf/3.02-scope.md and docs/perf/3.02-plan-baselines.md.
--
-- An account's history and balance-at-time reads order by the entry's
-- `sequence`, which lived only on journal_entries, so each of an account's
-- lines did a primary-key lookup into that table to reach it — ten million
-- lookups per read on a hot account. Carrying the entry's sequence onto each
-- line lets one covering index serve those reads from the index alone, with no
-- join to journal_entries.

ALTER TABLE journal_lines ADD COLUMN entry_seq BIGINT;

-- Backfill existing lines from their entry. The append-only guard (INV-9)
-- blocks UPDATE for everyone, so it is suspended for this one derived-column
-- backfill — which changes no existing value's meaning, only fills a new
-- column from the entry's own sequence — then restored immediately.
ALTER TABLE journal_lines DISABLE TRIGGER journal_lines_append_only;
UPDATE journal_lines l
   SET entry_seq = e.sequence
  FROM journal_entries e
 WHERE e.id = l.entry_id;
ALTER TABLE journal_lines ENABLE TRIGGER journal_lines_append_only;

ALTER TABLE journal_lines ALTER COLUMN entry_seq SET NOT NULL;

-- Covering index for account history (keyset and order by the entry sequence
-- then line number) and balance-at-time (the newest line at or before a
-- sequence): both are served index-only, with no journal_entries join.
CREATE INDEX journal_lines_account_seq_idx
    ON journal_lines (account_id, entry_seq, line_no)
    INCLUDE (side, amount, debits_after, credits_after);
