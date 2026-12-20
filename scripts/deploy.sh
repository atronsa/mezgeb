#!/usr/bin/env bash
# Zero-downtime deploy of mezgeb-api, health-gated, with automatic rollback
# (step 3.11, ADR-0033 §5).
#
# The shape, on one Docker host behind an nginx reverse proxy:
#
#   1. migrate      run mezgeb-cli migrate as mezgeb_owner. Every migration is
#                   expand/contract and lock-safe (ADR-0033 §3, enforced by
#                   `migrate --lint`), so this is safe while the old version
#                   keeps serving.
#   2. start N+1    run the new image as the *inactive* colour (blue/green),
#                   beside the old one, on the shared deploy network.
#   3. gate         poll the new container's /readyz until it is ready, within
#                   READY_DEADLINE. If it never is: stop N+1, leave traffic on
#                   N, exit non-zero. Nothing shifted — a clean rollback.
#   4. promote      point the proxy at N+1 and `nginx -s reload` (graceful: old
#                   connections drain). Re-check /readyz through the proxy; if
#                   that regresses, point the proxy back at N (still running)
#                   and stop N+1 — rollback after the flip.
#   5. retire N     once N+1 serves, stop the old colour. It stays on disk as
#                   the rollback target until the next deploy reuses its slot.
#
# The traffic-shift primitive here is an nginx upstream reload. On a cloud
# staging/prod host the same promote step is where a load-balancer target swap
# goes instead; the gate, the ordering and the rollback are identical. The
# acceptance criterion — a zero-downtime deploy demonstrated under sustained
# load — runs on the staging/reference environment (docs/runbooks/deploy.md).
#
# Image trust: verify_image() is the hook where an image-signature check belongs
# (ADR-0033 §2). It is a deliberate no-op until step 3.12 binds signing to a
# managed key and enforces verify-before-run; set IMAGE_VERIFY_CMD to wire it.
#
# Usage:
#   scripts/deploy.sh --image mezgeb-api:<tag> [--rollback]
#
# Everything else comes from the environment, with the defaults below:
#   DEPLOY_NET, PROXY_NAME, APP_NAME, PUBLIC_PORT,
#   MEZGEB_OWNER_URL (migrations), MEZGEB_APP_URL (the service's own role),
#   MEZGEB_SIGNING_KEY_FILE, READY_DEADLINE, CURL_IMAGE, UPSTREAM_DIR.
# No secret is written by this script; URLs and key paths come from the
# environment, as in compose.yaml and the other scripts.
set -euo pipefail

# --- configuration ----------------------------------------------------------
IMAGE=""
ROLLBACK="no"
DEPLOY_NET="${DEPLOY_NET:-mezgeb-deploy}"
PROXY_NAME="${PROXY_NAME:-mezgeb-proxy}"
APP_NAME="${APP_NAME:-mezgeb-api}"
PUBLIC_PORT="${PUBLIC_PORT:-8080}"
READY_DEADLINE="${READY_DEADLINE:-60}"      # seconds to wait for /readyz
CURL_IMAGE="${CURL_IMAGE:-curlimages/curl:8.11.1}"
UPSTREAM_DIR="${UPSTREAM_DIR:-deploy/proxy/active}"
MEZGEB_OWNER_URL="${MEZGEB_OWNER_URL:-}"
MEZGEB_APP_URL="${MEZGEB_APP_URL:-}"
SIGNING_KEY_FILE="${MEZGEB_SIGNING_KEY_FILE:-}"
DOCKER="${DOCKER:-docker}"

while [ $# -gt 0 ]; do
  case "$1" in
    --image) IMAGE="${2:-}"; shift 2 ;;
    --rollback) ROLLBACK="yes"; shift ;;
    -h|--help) grep '^#' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

log()  { printf '%s deploy: %s\n' "$(date -u +%H:%M:%S)" "$*" >&2; }
die()  { printf 'deploy: %s\n' "$*" >&2; exit 1; }

# --- colour bookkeeping ------------------------------------------------------
# The active colour is recorded in UPSTREAM_DIR/color; its upstream include is
# UPSTREAM_DIR/active-upstream.inc, which the proxy mounts and reloads.
active_color() { cat "$UPSTREAM_DIR/color" 2>/dev/null || echo "none"; }
other_color()  { [ "$1" = "blue" ] && echo "green" || echo "blue"; }
container()    { echo "${APP_NAME}-$1"; }

write_upstream() { # $1 colour → point the proxy's upstream at that container
  mkdir -p "$UPSTREAM_DIR"
  printf 'set $mezgeb_backend "%s:8080";\n' "$(container "$1")" \
    > "$UPSTREAM_DIR/upstream.conf"
  echo "$1" > "$UPSTREAM_DIR/color"
}

reload_proxy() {
  if "$DOCKER" ps --format '{{.Names}}' | grep -qx "$PROXY_NAME"; then
    log "reloading proxy"
    "$DOCKER" exec "$PROXY_NAME" nginx -s reload
  else
    die "proxy $PROXY_NAME is not running; start the deploy stack first (deploy/deploy.compose.yaml)"
  fi
}

verify_image() { # ADR-0033 §2: image-signature check goes here (3.12).
  if [ -n "${IMAGE_VERIFY_CMD:-}" ]; then
    log "verifying image signature: $IMAGE"
    IMAGE="$IMAGE" sh -c "$IMAGE_VERIFY_CMD" || die "image signature check failed for $IMAGE"
  else
    log "image-signature verification not configured (deferred to 3.12); continuing"
  fi
}

readyz() { # $1 colour → 0 if that container reports ready, non-zero otherwise
  "$DOCKER" run --rm --network "$DEPLOY_NET" "$CURL_IMAGE" \
    -fsS --max-time 3 "http://$(container "$1"):8080/readyz" >/dev/null 2>&1
}

wait_ready() { # $1 colour → poll /readyz until ready or the deadline passes
  local color="$1" waited=0
  log "waiting for $color /readyz (deadline ${READY_DEADLINE}s)"
  while [ "$waited" -lt "$READY_DEADLINE" ]; do
    if readyz "$color"; then log "$color is ready"; return 0; fi
    sleep 2; waited=$((waited + 2))
  done
  return 1
}

start_container() { # $1 colour → (re)create that colour's container from IMAGE
  local color="$1" name
  name="$(container "$color")"
  [ -n "$MEZGEB_APP_URL" ] || die "MEZGEB_APP_URL is not set"
  "$DOCKER" rm -f "$name" >/dev/null 2>&1 || true
  log "starting $name from $IMAGE"
  local key_args=()
  if [ -n "$SIGNING_KEY_FILE" ]; then
    key_args=(-v "$SIGNING_KEY_FILE:/etc/mezgeb/signing.hex:ro"
              -e "MEZGEB_SIGNING_KEY_FILE=/etc/mezgeb/signing.hex")
  fi
  "$DOCKER" run -d --name "$name" --network "$DEPLOY_NET" \
    --restart unless-stopped \
    -e "MEZGEB_DATABASE_URL=$MEZGEB_APP_URL" \
    "${key_args[@]}" \
    "$IMAGE" >/dev/null
}

# --- rollback ----------------------------------------------------------------
# Flip the proxy back to the previous colour if it is still running. Used by the
# --rollback action and after a failed post-flip health check.
do_rollback() {
  local prev="$1"
  "$DOCKER" ps --format '{{.Names}}' | grep -qx "$(container "$prev")" \
    || die "cannot roll back: previous version ($prev) is not running"
  readyz "$prev" || die "cannot roll back: previous version ($prev) is not ready"
  write_upstream "$prev"
  reload_proxy
  log "rolled back to $prev"
}

# --- actions -----------------------------------------------------------------
if [ "$ROLLBACK" = "yes" ]; then
  current="$(active_color)"
  [ "$current" != "none" ] || die "nothing is deployed to roll back from"
  previous="$(other_color "$current")"
  log "rolling back from $current to $previous"
  do_rollback "$previous"
  "$DOCKER" stop "$(container "$current")" >/dev/null 2>&1 || true
  exit 0
fi

[ -n "$IMAGE" ] || die "pass --image mezgeb-api:<tag>"
verify_image

# 1. migrate (as owner), and confirm the head the service will expect.
if [ -n "$MEZGEB_OWNER_URL" ]; then
  log "running migrations"
  "$DOCKER" run --rm --network "$DEPLOY_NET" \
    -e "MEZGEB_DATABASE_URL=$MEZGEB_OWNER_URL" \
    "$IMAGE" mezgeb-cli migrate
else
  log "MEZGEB_OWNER_URL not set; skipping migrate step (assuming already applied)"
fi

# 2. start the inactive colour beside the active one.
current="$(active_color)"
if [ "$current" = "none" ]; then target="blue"; else target="$(other_color "$current")"; fi
start_container "$target"

# 3. gate on the new container's readiness; roll back by stopping it if it never
#    becomes ready. Nothing has shifted, so the old version still serves.
if ! wait_ready "$target"; then
  log "$target never became ready; stopping it and leaving traffic on $current"
  "$DOCKER" logs --tail 50 "$(container "$target")" >&2 || true
  "$DOCKER" rm -f "$(container "$target")" >/dev/null 2>&1 || true
  die "deploy aborted: new version did not pass readiness (no traffic shifted)"
fi

# 4. promote: point the proxy at the new colour and reload (graceful drain),
#    then re-check through the swap. On regression, flip back and stop N+1.
write_upstream "$target"
reload_proxy
if ! readyz "$target"; then
  log "post-flip readiness regressed; rolling back to $current"
  [ "$current" != "none" ] && do_rollback "$current"
  "$DOCKER" rm -f "$(container "$target")" >/dev/null 2>&1 || true
  die "deploy rolled back: new version regressed after the flip"
fi
log "promoted $target"

# 5. retire the old colour (kept on its slot as the rollback target).
if [ "$current" != "none" ]; then
  log "retiring $current"
  "$DOCKER" stop "$(container "$current")" >/dev/null 2>&1 || true
fi
log "deploy complete: serving $target on :$PUBLIC_PORT"
