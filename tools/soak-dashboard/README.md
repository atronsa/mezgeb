# Soak dashboard

An offline, single-file dashboard for the step 3.01 soak test. It reads the time
series `mezgeb-bench --soak` writes and plots throughput, latency percentiles,
PostgreSQL connections and (optionally) server memory over the run, so latency
drift and connection/memory growth are visible rather than inferred.

No build step, no network, no dependencies. `index.html` opens straight from
disk.

## Produce a run

```sh
cargo build --release -p mezgeb-bench

# (optional) capture server memory alongside the run
scripts/soak-sample.sh --interval 60 --duration 3700 --out soak-memory.csv &

target/release/mezgeb-bench \
    --database-url postgres://postgres:postgres@localhost:55432/postgres \
    --soak --rate 200 --workers 64 \
    --wallets 1000 --merchants 1000 --zipf 1.0 \
    --warmup 30 --seconds 3600 --bucket-secs 60 \
    --metrics-out soak.json
```

- `--soak` runs the realistic workload **open loop** at `--rate` (required) for a
  long `--seconds`, recording one point per `--bucket-secs`.
- `--metrics-out` writes the JSON the dashboard reads.
- The harness judges **latency drift** (last third vs. first third) and
  **connection growth** (last sample vs. first) and prints PASS/FAIL; the exit
  code is 0 only on PASS.

## View it

1. Open `tools/soak-dashboard/index.html` in a browser.
2. **Load run JSON** → pick `soak.json`.
3. Optionally **Memory CSV** → pick `soak-memory.csv` (it aligns to the run via
   the JSON's `started_unix`).

Everything runs locally in the page; nothing is uploaded.

## Reading it

- **Flat lines are the point.** A healthy soak shows steady throughput, flat
  latency percentiles, flat connections and flat memory.
- The latency chart draws the **first-third p99** and the **+20 % drift limit**
  as reference lines; the connections chart draws the **pool max**.
- Colour is one cherry accent over neutral inks; every series is also
  distinguished by line style, a direct label and a legend, and a full data
  table is under the charts — so nothing depends on colour alone. Light/dark
  follows the system, with a manual toggle.

## Caveat on where the numbers come from

On a developer box the sustainable rate is far below the T1 target, so a soak run
here validates the **tooling**, not capacity. The 1-hour acceptance soak at T1
belongs on pinned reference hardware — see `docs/perf/3.01-acceptance-status.md`.
