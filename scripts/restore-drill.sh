#!/usr/bin/env bash
# The monthly restore drill (step 3.10, ADR-0032). Runs restore-verify.sh
# against a throwaway scratch cluster, restoring the latest backup, and appends
# a dated record (PASS/FAIL and the measured RTO) to the drill log. A backup you
# have never restored is a hope, not a backup — this proves it, every month.
#
# Wire it up with deploy/backup/mezgeb-restore-drill.{service,timer}, or any
# scheduler. It expects the same environment as restore-verify.sh.
#
# Env (all overridable):
#   DRILL_STANZA        pgBackRest stanza         (default: mezgeb)
#   DRILL_PGDATA        scratch data directory    (required)
#   DRILL_CHECKPOINTS   off-database checkpoints  (required)
#   DRILL_DATABASE_URL  scratch connection URL    (required)
#   DRILL_LOG           drill record file         (default: /var/log/mezgeb/restore-drill.log)
set -euo pipefail

STANZA="${DRILL_STANZA:-mezgeb}"
PGDATA="${DRILL_PGDATA:-}"
CHECKPOINTS="${DRILL_CHECKPOINTS:-}"
DATABASE_URL="${DRILL_DATABASE_URL:-}"
LOG="${DRILL_LOG:-/var/log/mezgeb/restore-drill.log}"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
when="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

: "${PGDATA:?DRILL_PGDATA is required}"
: "${CHECKPOINTS:?DRILL_CHECKPOINTS is required}"
: "${DATABASE_URL:?DRILL_DATABASE_URL is required}"

mkdir -p "$(dirname "$LOG")"

if output=$("$here/restore-verify.sh" \
        --stanza "$STANZA" \
        --pgdata "$PGDATA" \
        --target latest \
        --checkpoints "$CHECKPOINTS" \
        --database-url "$DATABASE_URL" \
        --yes 2>&1); then
    rto=$(printf '%s\n' "$output" | sed -n 's/.*rto_total_seconds=\([0-9]*\).*/\1/p' | tail -1)
    echo "$when drill=PASS stanza=$STANZA rto_total_seconds=${rto:-unknown}" | tee -a "$LOG"
    exit 0
else
    status=$?
    echo "$when drill=FAIL stanza=$STANZA exit=$status" | tee -a "$LOG"
    printf '%s\n' "$output" >&2
    exit "$status"
fi
