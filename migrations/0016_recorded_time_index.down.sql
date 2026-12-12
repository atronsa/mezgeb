-- Reverse 0016: drop the recorded-time index.

DROP INDEX IF EXISTS journal_entries_recorded_time_idx;
