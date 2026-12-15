-- Line recorded-time denormalisation (step 3.04, ADR-0024). Documented in
-- docs/db-schema.md.
--
-- Monthly range partitioning (ADR-0024) partitions journal_entries on
-- recorded_time. journal_lines must partition the same way, so each line sits in
-- the same month partition as its entry and the parent/child foreign key can be
-- re-expressed as (entry_id, recorded_time) -> journal_entries (id,
-- recorded_time) once both carry the partition key. A line has no timestamp of
-- its own, so the entry's recorded_time is carried onto each line -- the same
-- denormalisation move #1 (0015) made for the entry sequence.
--
-- Landed ahead of the partition conversion: the column is written by the posting
-- path now and is simply unused until the tables are partitioned.

ALTER TABLE journal_lines ADD COLUMN recorded_time TIMESTAMPTZ;

-- Backfill existing lines from their entry. The append-only guard (INV-9) blocks
-- UPDATE for everyone, so it is suspended for this one derived-column backfill --
-- which changes no existing value's meaning, only fills a new column from the
-- entry's own recorded_time -- then restored immediately (as 0015 did).
ALTER TABLE journal_lines DISABLE TRIGGER journal_lines_append_only;
UPDATE journal_lines l
   SET recorded_time = e.recorded_time
  FROM journal_entries e
 WHERE e.id = l.entry_id;
ALTER TABLE journal_lines ENABLE TRIGGER journal_lines_append_only;

ALTER TABLE journal_lines ALTER COLUMN recorded_time SET NOT NULL;
