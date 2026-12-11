-- Reverse 0015: drop the covering index and the denormalised column.

DROP INDEX IF EXISTS journal_lines_account_seq_idx;

ALTER TABLE journal_lines DROP COLUMN IF EXISTS entry_seq;
