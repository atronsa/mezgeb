# Runbook: Archiving and Restoring a Month

[Runbooks](README.md) · Code: [`crates/engine/src/archival.rs`](../../crates/engine/src/archival.rs) · Step: [3.04](../roadmap/phase-3-scale-and-integration/04-partitioning-and-archival.md) · Decision: [ADR-0024](../adr/0024-monthly-partitioning-and-global-keys.md)

`audit_events`, `journal_entries` and `journal_lines` are range-partitioned
by month. Once a month is old enough — its period closed, its chains
checkpointed and published — its partition can be **detached** from the live
table. The rows stay in the database as a standalone table, out of the live
table's indexes, autovacuum and backups, where they can be exported and moved
to cheaper storage. **Nothing is deleted within the retention period.**

| | |
|---|---|
| Who | The on-call operator, deliberately, never a scheduler |
| When | A month that is closed and past the retention-to-live threshold |
| Takes | Seconds for the detach; the export takes as long as the month is large |
| Command | `mezgeb-cli archive-partition --month YYYY-MM` (add `--restore` to attach back) |
| Connects as | `mezgeb_owner` — it alters the partitioned tables |
| Safe to repeat | Archiving a month twice is refused once it is detached; restoring it twice is refused once it is attached |

## What archiving does

`archive-partition --month YYYY-MM` detaches that month's partition from all
three tables in one transaction, in the order the foreign keys demand:

1. `journal_lines_YYYYMM` is detached first (it is the referencing side).
2. The composite key the detached table keeps into `journal_entries` is
   dropped; its per-partition clones cascade. The account and currency keys
   are left, so the archived rows still describe themselves.
3. `journal_entries_YYYYMM` is detached.
4. `audit_events_YYYYMM` is detached — it has no incoming key.

It refuses a month that is not yet in the past, or whose partitions are not
attached. It prints a row count and a checksum per table:

```
month 2025-06:
  journal_entries_202506: 184210 row(s), checksum 2d0a4961645eec8582ff598e027b3abb
  journal_lines_202506: 512847 row(s), checksum 4e1681054edaea4eb4ef88e75bad0f41
  audit_events_202506: 184210 row(s), checksum 9f1c...
```

The checksum is order-independent — each row is hashed and the hashes are
sorted — so it identifies the month's content regardless of physical layout.
**Record these checksums.** They are what proves an export, and later a
restore, is the same data.

## The procedure

1. **Confirm the month is finished.** Its period is closed (`close-period`),
   its chains are verified and its checkpoint published
   (`tamper-evidence`), and it reconciles (`reconciliation`). Never archive a
   month still open to adjustment.
2. **Detach it.** `mezgeb-cli archive-partition --month YYYY-MM`. Record the
   printed checksums in the archival log.
3. **Export with checksums.** Dump the three standalone tables and keep the
   dump off the primary database:
   ```
   pg_dump --table=public.journal_entries_YYYYMM \
           --table=public.journal_lines_YYYYMM \
           --table=public.audit_events_YYYYMM \
           --format=custom --file=YYYYMM.dump "$DATABASE_URL"
   sha256sum YYYYMM.dump > YYYYMM.dump.sha256
   ```
   Store the dump and its `sha256` in the retention archive. The per-table
   checksums from step 2 verify the dump restores the same rows.
4. **Keep, or move.** Within the retention period the data must remain
   recoverable. Either leave the standalone tables in place (detached, so out
   of the live table's cost), or, once the dump is verified and stored, free
   the space:
   ```
   DROP TABLE public.journal_lines_YYYYMM;
   DROP TABLE public.journal_entries_YYYYMM;
   DROP TABLE public.audit_events_YYYYMM;
   ```
   Drop the lines table before the entries table. **Only drop after the dump
   is verified**, never within the retention period if no dump is kept.

## Restoring a month

This is the step's exit gate, and the [archival test](../../crates/engine/tests/archival.rs)
rehearses it end to end against a live database.

- **If the standalone tables are still present** (archived but not dropped):
  `mezgeb-cli archive-partition --month YYYY-MM --restore`. It attaches
  `journal_entries` first, then `journal_lines` (which re-validates the
  composite key against the re-attached entries), then `audit_events`, and
  prints the same per-table checksums. Compare them to the ones recorded at
  archival: equal means the restored data is byte-for-byte what was archived.
- **If the tables were dropped**, first bring them back from the dump, then
  attach:
  ```
  pg_restore --dbname="$DATABASE_URL" YYYYMM.dump
  mezgeb-cli archive-partition --month YYYY-MM --restore
  ```
  Verify the sha256 of the dump before restoring, and the printed checksums
  after attaching.

A restore puts the month back on the live tables, visible to every query and
to `verify`, exactly as before it was archived.

## Never

- Never archive a month whose period is still open, or whose chains have not
  been checkpointed and published — archive only settled history.
- Never drop a standalone table before its export is written and its sha256
  recorded, and never within the retention period without a kept export.
- Never detach or attach these partitions by hand. The order and the foreign
  key the detached `journal_lines` keeps are easy to get wrong; the command
  does them in one transaction, all or nothing.
- Never rename a standalone table off `<table>_YYYYMM`; `--restore` finds it
  by that name.
