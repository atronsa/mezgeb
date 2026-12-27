#!/usr/bin/env bash
# Local dry-run of the step-3.16 machinery, for $0 on a laptop (no AWS).
#
# Step 3.16 (shadow operation + Phase 3 exit) ultimately needs a live reference
# environment for its 14-day-clean window and its pinned-hardware numbers
# (deploy/aws, docs/runbooks/aws-reference-env.md). But almost all of the WORK —
# replaying a legacy snapshot, triaging the discrepancies it surfaces, proving
# the ledger verifies, and exercising the shadow-compare classifier and its
# metrics/report output — can be rehearsed locally against the compose stack.
# Doing it here means any real bug in those paths surfaces now, for free, while
# the mezgeb.io site and the AWS Activate credits are still in flight.
#
# What it runs, against docker compose's PostgreSQL:
#   1. migrate + create the `migration` client
#   2. import  — replay migration/sample-snapshot.toml; the two deliberate
#                exceptions (a bank fee routed to reconciliation, an INV-8
#                overdraft the legacy ledger allowed) are the discrepancy log
#   3. verify  — --full (balances == journal) and --chain (hash chain intact)
#   4. idempotency — re-import is a no-op; balances identical
#   5. shadow-compare — a clean baseline generated from the DB itself, then a
#                perturbed copy to prove detection + classification + metrics
#   6. benchmark (optional) — mezgeb-bench --rehearse, if a Rust toolchain is
#                present; numbers are LAPTOP numbers, never the reference figures
#
# Artifacts (the discrepancy/exception logs, verify output, shadow report +
# Prometheus textfile, benchmark log) are written under
# artifacts/dry-run-3.16/<timestamp>/ for review.
#
# Usage:
#   scripts/dry-run-3.16.sh            # run everything, leave the stack up
#   scripts/dry-run-3.16.sh --down     # tear the compose stack down at the end
#   scripts/dry-run-3.16.sh --no-bench # skip the benchmark even if cargo exists
#
# Prerequisites: docker + docker compose. Run from the repository root. Safe to
# re-run: the ledger is idempotent and the script recreates artifacts per run.
set -euo pipefail
export MSYS_NO_PATHCONV=1   # keep Git Bash from mangling container paths on Windows

DOWN="no"; RUN_BENCH="auto"
for a in "$@"; do case "$a" in
  --down) DOWN="yes" ;;
  --no-bench) RUN_BENCH="no" ;;
  -h|--help) grep '^#' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
  *) echo "unknown argument: $a" >&2; exit 2 ;;
esac; done

cd "$(dirname "$0")/.."
REPO="$(pwd -W 2>/dev/null || pwd)"      # a Windows path under Git Bash, else POSIX
TS="$(date -u +%Y%m%dT%H%M%SZ)"
OUT="artifacts/dry-run-3.16/$TS"
mkdir -p "$OUT"

DC="docker compose"
export COMPOSE_PROFILES=api   # so `compose run migrate` can use the profiled build service
PG_URL_OWNER="postgres://mezgeb_owner:mezgeb_owner@postgres:5432/mezgeb"
PG_URL_APP="postgres://mezgeb_app:mezgeb_app@postgres:5432/mezgeb"
PG_URL_ADMIN="postgres://mezgeb_admin:mezgeb_admin@postgres:5432/mezgeb"
PG_URL_VERIFIER="postgres://mezgeb_verifier:mezgeb_verifier@postgres:5432/mezgeb"

PASS=0; FAIL=0
step() { printf '\n\033[1m== %s ==\033[0m\n' "$*"; }
ok()   { printf '  \033[32mPASS\033[0m %s\n' "$*"; PASS=$((PASS+1)); }
bad()  { printf '  \033[31mFAIL\033[0m %s\n' "$*"; FAIL=$((FAIL+1)); }

# Run mezgeb-cli from the freshly built image, on the compose network, with the
# repo mounted at /work so it can read the snapshot, chart and mapping files.
cli() { # cli <role-url> <args...>
  local url="$1"; shift
  $DC run --rm --no-deps \
    -v "$REPO:/work" -w /work \
    -e "MEZGEB_DATABASE_URL=$url" \
    -e "MEZGEB_SIGNING_KEY_FILE=/work/deploy/signing.dev.hex" \
    -e "MEZGEB_ALLOW_DEVELOPMENT_KEY=true" \
    migrate mezgeb-cli "$@"
}

psql_q() { $DC exec -T postgres psql -U postgres -d mezgeb "$@"; }

cleanup() { if [ "$DOWN" = "yes" ]; then step "Tearing down"; $DC down -v || true; fi; }
trap cleanup EXIT

# --- 0. bring up the database + build the image -----------------------------
step "Bringing up PostgreSQL and building the image"
$DC up -d postgres
# wait for health
for i in $(seq 1 60); do
  if $DC exec -T postgres pg_isready -U postgres >/dev/null 2>&1; then break; fi
  sleep 1
done
$DC build migrate >/dev/null
ok "database up, image built"

# --- 1. migrate + migration client ------------------------------------------
step "1. Migrate and create the migration client"
cli "$PG_URL_OWNER" migrate 2>&1 | tee "$OUT/01-migrate.log"
# The importer looks the client up by name; create it (idempotent-ish: ignore
# an 'already exists' error so re-runs are clean).
if cli "$PG_URL_ADMIN" client create migration 2>&1 | tee "$OUT/01-client.log"; then
  ok "migrated; migration client ready"
else
  if grep -qi "exist" "$OUT/01-client.log"; then ok "migration client already present"; else bad "could not create migration client"; fi
fi

# --- 2. replay (historical import) ------------------------------------------
step "2. Replay the sample legacy snapshot (3.14)"
if cli "$PG_URL_APP" import \
      --snapshot migration/sample-snapshot.toml \
      --chart charts/wallet-provider.toml \
      --mapping migration/transaction-map.toml \
      --client migration \
      --report /work/"$OUT"/02-import-report.md 2>&1 | tee "$OUT/02-import.log"; then
  ok "replay reconciled (every account matched or explained; fee total matched)"
else
  bad "replay reported an unexplained discrepancy — see $OUT/02-import-report.md"
fi

# --- 3. verify balances and the hash chain ----------------------------------
step "3. Verify balances (--full) and the hash chain (--chain)"
# verify runs as mezgeb_verifier: `--full` records a row in verification_checkpoints,
# and only mezgeb_verifier is granted SELECT,INSERT there (migrations/0004, and how
# scripts/chaos*.sh and scripts/restore-verify.sh run it). mezgeb_app cannot write it.
if cli "$PG_URL_VERIFIER" verify --full 2>&1 | tee "$OUT/03-verify-full.log"; then
  ok "balances equal the journal (INV)"; else bad "balance verify failed"; fi
if cli "$PG_URL_VERIFIER" verify --chain 2>&1 | tee "$OUT/03-verify-chain.log"; then
  ok "hash chain intact"; else bad "chain verify failed"; fi

# --- 4. idempotency: a second replay changes nothing ------------------------
step "4. Idempotency — re-import is a no-op"
before="$(psql_q -tAc "SELECT count(*) FROM journal_lines")"
cli "$PG_URL_APP" import \
    --snapshot migration/sample-snapshot.toml \
    --chart charts/wallet-provider.toml \
    --mapping migration/transaction-map.toml \
    --client migration \
    --report /work/"$OUT"/04-reimport-report.md >/dev/null 2>&1 || true
after="$(psql_q -tAc "SELECT count(*) FROM journal_lines")"
if [ "$before" = "$after" ]; then ok "line count unchanged ($before)"; else bad "re-import changed line count ($before -> $after)"; fi

# --- 5. shadow-compare: clean baseline, then a planted discrepancy ----------
step "5. Shadow-compare (3.15/3.16 classifier)"
# The postgres container does not mount the repo, so feed the generator on stdin.
psql_q -tA < scripts/shadow-legacy-from-db.sql > "$OUT/05-legacy.toml"
cp "$OUT/05-legacy.toml" "$OUT/05-legacy-clean.toml"
if cli "$PG_URL_APP" shadow-compare \
      --legacy /work/"$OUT"/05-legacy-clean.toml \
      --chart charts/wallet-provider.toml \
      --report /work/"$OUT"/05-shadow-clean.md \
      --metrics /work/"$OUT"/05-shadow-clean.prom 2>&1 | tee "$OUT/05-shadow-clean.log"; then
  ok "clean baseline: zero discrepancies"
else
  bad "clean baseline unexpectedly diverged — see $OUT/05-shadow-clean.md (generator vs engine drift)"
fi
# Plant a balance discrepancy on the first declared account and confirm it is caught.
awk 'BEGIN{done=0} /^balance = /{ if(!done){ sub(/[0-9-]+$/, $3 + 100); done=1 } } {print}' \
    "$OUT/05-legacy.toml" > "$OUT/05-legacy-perturbed.toml"
if cli "$PG_URL_APP" shadow-compare \
      --legacy /work/"$OUT"/05-legacy-perturbed.toml \
      --chart charts/wallet-provider.toml \
      --report /work/"$OUT"/05-shadow-perturbed.md \
      --metrics /work/"$OUT"/05-shadow-perturbed.prom >/dev/null 2>&1; then
  bad "planted discrepancy was NOT detected (shadow-compare returned success)"
else
  if grep -qi "balance" "$OUT/05-shadow-perturbed.md"; then
    ok "planted discrepancy detected and classified (see $OUT/05-shadow-perturbed.md)"
  else
    bad "shadow-compare failed but did not classify the discrepancy as a balance divergence"
  fi
fi

# --- 6. benchmark (optional; LAPTOP numbers, not the reference figures) ------
step "6. Benchmark / migration rehearsal (optional)"
if [ "$RUN_BENCH" != "no" ] && command -v cargo >/dev/null 2>&1; then
  echo "  running mezgeb-bench --rehearse (laptop numbers; the real figures come from pinned reference hardware on AWS)"
  if cargo run --release -q -p mezgeb-bench -- \
        --rehearse --entries 20000 --rehearse-months 6 \
        --database-url "postgres://postgres:postgres@localhost:55432/postgres" \
        2>&1 | tee "$OUT/06-rehearse.log"; then
    ok "rehearsal completed (see $OUT/06-rehearse.log — LAPTOP numbers only)"
  else
    bad "rehearsal run failed"
  fi
else
  echo "  skipped (no Rust toolchain, or --no-bench). mezgeb-bench is not in the"
  echo "  runtime image; run it with cargo, or on the AWS reference host."
fi

# --- summary ----------------------------------------------------------------
step "Summary"
echo "  artifacts: $OUT/"
echo "  passed: $PASS   failed: $FAIL"
if [ "$FAIL" -gt 0 ]; then
  echo "  -> triage each failure to a root cause and add a regression test (3.16 §4)."
  exit 1
fi
echo "  -> local 3.16 machinery is green. The 14-day clean window and the"
echo "     pinned-hardware numbers still require the AWS reference env."
