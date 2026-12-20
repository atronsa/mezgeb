#!/usr/bin/env bash
# Restore the ledger to a point in time and PROVE the restore is correct
# (step 3.10, ADR-0032). This is what makes a backup real: a restore that does
# not verify clean and match the signed checkpoint is a FAILED restore.
#
# It runs against a SCRATCH PostgreSQL cluster (a DR host or a drill instance),
# never the primary: it stops PostgreSQL and replaces its data directory.
#
# Steps, timed end to end for the measured RTO:
#   1. pgbackrest restore --type=time --target=<timestamp> into $PGDATA
#   2. start PostgreSQL, wait for recovery to reach the target
#   3. mezgeb-cli verify --full          (stored balances == journal, INV)
#   4. mezgeb-cli verify --chain         (hash chains intact AND matching the
#                                         signed checkpoints kept off-database)
#
# Usage:
#   scripts/restore-verify.sh \
#       --stanza mezgeb \
#       --pgdata /var/lib/postgresql/18/scratch \
#       --target '2026-12-20 12:00:00+00'   # or: --target latest
#       --checkpoints /var/lib/mezgeb/checkpoints \
#       --database-url postgres://mezgeb_app:...@localhost:5432/mezgeb \
#       --yes
#
# Connection, credentials and the repository cipher pass come from the
# environment (PGBACKREST_*, PGHOST/PGPORT, MEZGEB_DATABASE_URL); none are
# written here.
set -euo pipefail

STANZA=""
PGDATA=""
TARGET="latest"
CHECKPOINTS=""
DATABASE_URL="${MEZGEB_DATABASE_URL:-}"
CONFIRM="no"
PG_CTL="${PG_CTL:-pg_ctl}"
PSQL="${PSQL:-psql}"
CLI="${MEZGEB_CLI:-mezgeb-cli}"
RECOVERY_TIMEOUT="${RECOVERY_TIMEOUT:-3600}" # seconds to wait for recovery

die() { echo "restore-verify: $*" >&2; exit 2; }

while [ $# -gt 0 ]; do
    case "$1" in
        --stanza)       STANZA="$2"; shift 2 ;;
        --pgdata)       PGDATA="$2"; shift 2 ;;
        --target)       TARGET="$2"; shift 2 ;;
        --checkpoints)  CHECKPOINTS="$2"; shift 2 ;;
        --database-url) DATABASE_URL="$2"; shift 2 ;;
        --yes)          CONFIRM="yes"; shift ;;
        *)              die "unknown argument: $1" ;;
    esac
done

[ -n "$STANZA" ]       || die "--stanza is required"
[ -n "$PGDATA" ]       || die "--pgdata is required (a SCRATCH data directory)"
[ -n "$CHECKPOINTS" ]  || die "--checkpoints is required (the off-database checkpoint copies)"
[ -n "$DATABASE_URL" ] || die "--database-url or MEZGEB_DATABASE_URL is required"
[ "$CONFIRM" = "yes" ] || die "refusing to replace $PGDATA without --yes (this is destructive)"

for tool in pgbackrest "$PG_CTL" "$PSQL" "$CLI"; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is not on PATH"
done

started_at=$(date +%s)
echo "restore-verify: restoring stanza '$STANZA' to target '$TARGET' into $PGDATA"

# 1. Stop any cluster on this scratch host, then restore.
"$PG_CTL" -D "$PGDATA" stop -m fast >/dev/null 2>&1 || true
if [ "$TARGET" = "latest" ]; then
    pgbackrest --stanza="$STANZA" --delta --type=default restore
else
    pgbackrest --stanza="$STANZA" --delta \
        --type=time --target="$TARGET" --target-action=promote restore
fi

# 2. Start PostgreSQL and wait for recovery to finish.
"$PG_CTL" -D "$PGDATA" start -w -t "$RECOVERY_TIMEOUT"
deadline=$(( $(date +%s) + RECOVERY_TIMEOUT ))
while :; do
    in_recovery=$("$PSQL" "$DATABASE_URL" -tAc "SELECT pg_is_in_recovery()" 2>/dev/null || echo "error")
    case "$in_recovery" in
        f) break ;;                          # recovery complete, read/write
        t) : ;;                              # still replaying
        *) : ;;                              # not up yet
    esac
    [ "$(date +%s)" -lt "$deadline" ] || die "recovery did not complete within ${RECOVERY_TIMEOUT}s"
    sleep 2
done
restored_at=$(date +%s)
echo "restore-verify: recovery complete in $(( restored_at - started_at ))s"

# 3. Prove the balances equal the journal.
echo "restore-verify: verifying balances (verify --full)"
"$CLI" verify --full --database-url "$DATABASE_URL"

# 4. Prove the hash chains are intact and match the signed checkpoints.
echo "restore-verify: verifying the hash chains against the checkpoints"
"$CLI" verify --chain --checkpoints "$CHECKPOINTS" --database-url "$DATABASE_URL"

finished_at=$(date +%s)
echo "restore-verify: PASS"
echo "restore-verify: rto_restore_seconds=$(( restored_at - started_at )) rto_total_seconds=$(( finished_at - started_at )) target='$TARGET'"
