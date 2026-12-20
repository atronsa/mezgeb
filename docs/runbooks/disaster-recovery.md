# Disaster-recovery runbook

[Runbooks](README.md) · Step: [3.10 Backups, PITR and DR](../roadmap/phase-3-scale-and-integration/10-backups-and-disaster-recovery.md) · Decision: [ADR-0032](../adr/0032-backups-and-disaster-recovery.md)

How to recover the ledger from backups and **prove the result is correct**, how
to restore to a point in time, and how to run the monthly drill. The backup
posture is cold point-in-time restore with pgBackRest ([ADR-0032](../adr/0032-backups-and-disaster-recovery.md));
configuration is in [`deploy/backup/`](../../deploy/backup/README.md).

**Objectives.** RPO: at most the unarchived-WAL window (bounded by
`archive_timeout`, target seconds). RTO: within four hours at the current data
size — confirmed by the drills. Both improve only with the deferred hot standby.

**The rule.** A restore is correct only if `verify --full` is clean **and**
`verify --chain` matches the signed checkpoint. A restore that does not is a
failed restore — do not put it into service.

## Before you need it

- The repository is encrypted and off-site; the cipher pass and object-store
  credentials are in the secret manager (never in git). Confirm you can read
  them from the DR host.
- The signed checkpoints are copied **off the database** (e.g. object store or
  git); `verify --chain --checkpoints <dir>` compares against them, so a restore
  cannot silently rewrite history. Confirm this copy exists and is current
  (`mezgeb-cli checkpoint export`).
- `pgbackrest --stanza=mezgeb check` passes on the primary (archiving + repo OK).

## Total loss of the primary (DR restore)

1. **Provision** a new PostgreSQL 18 host and install `pgbackrest.conf` and the
   repository secrets (`PGBACKREST_*`).
2. **Restore the latest backup** and let it replay all archived WAL:
   ```sh
   scripts/restore-verify.sh \
     --stanza mezgeb \
     --pgdata /var/lib/postgresql/18/data \
     --target latest \
     --checkpoints /var/lib/mezgeb/checkpoints \
     --database-url "$MEZGEB_DATABASE_URL" \
     --yes
   ```
   The script restores, starts PostgreSQL, waits for recovery, then runs
   `verify --full` and `verify --chain`. It prints `PASS` and the measured RTO,
   or fails loudly.
3. **If it printed PASS:** repoint the service (`MEZGEB_DATABASE_URL`) at the
   restored database and resume. Note the restored point (the last entry) and
   communicate the recovery point.
4. **If it did not:** do **not** serve from this restore. Read the verify output
   ([tamper-evidence.md](tamper-evidence.md) for a chain finding), try an earlier
   target (below), and escalate.

## Restore to a point in time (PITR)

To recover to just before a bad event (e.g. an erroneous bulk operation), give a
timestamp instead of `latest`:

```sh
scripts/restore-verify.sh --stanza mezgeb --pgdata /var/lib/postgresql/18/scratch \
  --target '2026-12-20 11:59:30+00' \
  --checkpoints /var/lib/mezgeb/checkpoints \
  --database-url "$MEZGEB_DATABASE_URL" --yes
```

Everything acknowledged at or before the target is present; anything after it is
not. `verify` confirms the restored ledger is internally consistent at that
point.

## The monthly drill (acceptance)

Automated by [`mezgeb-restore-drill.timer`](../../deploy/backup/mezgeb-restore-drill.timer),
which runs [`scripts/restore-drill.sh`](../../scripts/restore-drill.sh) against a
scratch cluster and appends a dated `PASS/FAIL` record with the measured RTO to
the drill log. **Acceptance (§7): keep two successful timed drill records.** If a
drill fails, treat it as a real DR incident — the backup is not trustworthy until
a drill passes again.

To run one by hand:

```sh
DRILL_PGDATA=/var/lib/postgresql/18/scratch \
DRILL_CHECKPOINTS=/var/lib/mezgeb/checkpoints \
DRILL_DATABASE_URL="postgres://mezgeb_app@localhost:5433/mezgeb" \
scripts/restore-drill.sh
```

## Exit-gate drill (§10)

To satisfy the exit gate, an operator performs a restore by following **only this
runbook** (no other guidance), on the staging/reference environment:

1. Start from "Total loss of the primary" above against a scratch host.
2. Confirm the script prints `PASS` and record the RTO.
3. Record the drill (date, target, RTO, result) alongside the acceptance drills.

## Recovery tests (§5)

- **Mid-load restore.** While a load is running against the primary, note a
  timestamp `T`, let more load run, then restore to `T` on a scratch host. Every
  entry acknowledged at or before `T` must be present and `verify --full` clean.
- **Total loss, timed.** Simulate loss of the primary and run the DR restore
  above end to end; the elapsed time is the RTO — it must be within target.

These run on the staging/reference environment.
