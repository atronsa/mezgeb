# Runbook: Maintaining Monthly Partitions

[Runbooks](README.md) · Code: [`crates/engine/src/partitions.rs`](../../crates/engine/src/partitions.rs) · Step: [3.04](../roadmap/phase-3-scale-and-integration/04-partitioning-and-archival.md) · Decision: [ADR-0024](../adr/0024-monthly-partitioning-and-global-keys.md)

`audit_events`, `journal_entries` and `journal_lines` are range-partitioned
by month on a timestamp. A row whose month has **no partition cannot be
written** — the posting fails. This job creates each coming month's
partition ahead of time, so a partition always exists before the calendar
reaches it. Run it **monthly**, with a few months of lead.

| | |
|---|---|
| Who | The on-call operator, or a scheduler |
| When | Monthly, well before month-end |
| Takes | Milliseconds; it only creates empty partitions |
| Command | `mezgeb-cli ensure-partitions [--months N]` |
| Connects as | `mezgeb_app` (the `mezgeb_ensure_*` functions are `SECURITY DEFINER`, so it need not own `CREATE`) |
| Safe to repeat | Yes — a month that already has its partition is left untouched |

## What the job does

For each partitioned table it ensures a partition exists for the current
month and the next `N` months (`--months`, **3** by default), creating only
the ones that are missing. Partitions are named deterministically,
`<table>_YYYYMM`, so the check for "does this month exist?" is exact and two
runs never collide.

It prints what it found, for example:

```
partitions ensured 3 month(s) ahead of the current month:
  audit_events: 5 partition(s), created 202703
  journal_entries: 5 partition(s), created 202703
  journal_lines: 5 partition(s), none created
```

Exit status is 0 unless it could not reach the database.

## How often, and how much lead

Monthly is enough with the default three months of lead: even if a run is
missed, the following month is still covered. Pick `--months` so that the
gap between scheduled runs is comfortably smaller than the lead — three
months of lead with a monthly run leaves two spare months at all times.

Run it once by hand after deploying the partitioning migrations, and again
whenever onboarding a load that will post far-future `recorded_time` rows
(there are none in normal operation — `recorded_time` is the server's own
clock, always the present).

## If a posting ever fails for a missing partition

The database error names the month:
`no partition of relation "journal_entries" found for row`. Run
`mezgeb-cli ensure-partitions` immediately; it creates the missing month and
postings resume. Then find out why the scheduled run did not keep ahead (a
paused scheduler, a lead shorter than the run interval) and fix that.

## Never

- Never `DROP` or `DETACH` a partition that still holds live months' data by
  hand; retention and archival have their own runbook and their own checks.
- Never create a partition with a name that is not `<table>_YYYYMM` — the
  job will not see it, and the deterministic naming is what keeps runs
  idempotent.
