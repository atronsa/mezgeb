#!/usr/bin/env bash
# Sample the PostgreSQL server's memory (and CPU) during a soak, so the soak
# dashboard can show whether memory climbs — the half of the step 3.01 soak
# requirement the Rust harness deliberately does not measure (server memory is
# a host property, not reachable portably over SQL).
#
# It writes CSV `unix_ts,mem_mib,cpu_pct`, one row per sample, which
# tools/soak-dashboard/index.html aligns to the run via the JSON's started_unix.
#
# Usage:
#   scripts/soak-sample.sh [--container NAME] [--interval SECS] [--duration SECS] [--out FILE]
# Defaults: container mezgeb-postgres-1, interval 10s, duration 3700s (just over
# an hour), out soak-memory.csv. Start it just before the soak:
#
#   scripts/soak-sample.sh --interval 60 --duration 3700 --out soak-memory.csv &
#   target/release/mezgeb-bench --soak --rate 200 --seconds 3600 --bucket-secs 60 \
#       --metrics-out soak.json ...
#
# Docker only: it reads `docker stats`. On a bare-metal reference host, point a
# similar one-liner at `ps -o rss= -p <pid>` instead; the CSV shape is the same.
set -u

container="mezgeb-postgres-1"
interval=10
duration=3700
out="soak-memory.csv"
while [ $# -gt 0 ]; do
  case "$1" in
    --container) container="$2"; shift 2 ;;
    --interval) interval="$2"; shift 2 ;;
    --duration) duration="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

if ! command -v docker >/dev/null 2>&1; then
  echo "docker not found; this sampler reads 'docker stats'." >&2
  exit 2
fi

echo "unix_ts,mem_mib,cpu_pct" > "$out"
echo "sampling $container every ${interval}s for up to ${duration}s -> $out" >&2

end=$(( $(date +%s) + duration ))
while [ "$(date +%s)" -lt "$end" ]; do
  ts=$(date +%s)
  # e.g. "123.4MiB / 1GiB 5.00%"
  line=$(docker stats --no-stream --format '{{.MemUsage}} {{.CPUPerc}}' "$container" 2>/dev/null)
  if [ -n "$line" ]; then
    mem=$(printf '%s' "$line" | awk '{print $1}')
    cpu=$(printf '%s' "$line" | awk '{print $NF}' | tr -d '%')
    # Normalise the memory figure to MiB.
    mib=$(printf '%s' "$mem" | awk '
      /GiB/ { sub(/GiB/,""); print $1*1024; next }
      /MiB/ { sub(/MiB/,""); print $1; next }
      /KiB/ { sub(/KiB/,""); print $1/1024; next }
      /GB/  { sub(/GB/,"");  print $1*953.674; next }
      /MB/  { sub(/MB/,"");  print $1*0.953674; next }
      { print 0 }')
    echo "${ts},${mib},${cpu}" >> "$out"
  fi
  sleep "$interval"
done
echo "done: $(wc -l < "$out") lines in $out" >&2
