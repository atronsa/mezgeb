-- Recorded-time index (step 3.02, move #2). Documented in docs/perf/3.02-scope.md.
--
-- Move #1 put the entry sequence on each line, so an account's history and
-- balance reads are index-only once expressed in terms of `entry_seq`. The API
-- queries take a *time*, though, not a sequence. INV-12 guarantees recorded_time
-- strictly increases with the posting sequence, so a time bound maps to a
-- sequence bound: the newest entry at or before the time. This index makes that
-- one lookup O(log n) instead of a sequential scan of journal_entries.
--
-- `sequence` is carried in the index so the lookup is index-only.

CREATE INDEX journal_entries_recorded_time_idx
    ON journal_entries (recorded_time, sequence);
