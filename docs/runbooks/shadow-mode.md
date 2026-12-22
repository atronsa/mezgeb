# Shadow-mode runbook

[Runbooks](README.md) · Step: [3.15 Shadow Mode](../roadmap/phase-3-scale-and-integration/15-shadow-mode.md) · Decision: [ADR-0038](../adr/0038-shadow-mode.md)

Operating Mezgeb in shadow mode: the old ledger stays authoritative while the
client also shadow-writes each posting to Mezgeb, and a nightly job compares the
two. The shadow alerts in `observability/alerts/mezgeb.rules.yml` link here; the
headings below are their `runbook_url` targets. The dashboard is
`observability/dashboards/mezgeb-shadow.json`.

## The nightly comparison

Run `mezgeb-cli shadow-compare` once a day against a **settled cutoff** — a time
far enough back that the shadow backlog for it has drained (so normal
asynchronous lag is not mistaken for a discrepancy):

```
mezgeb-cli shadow-compare \
    --legacy  shadow-report.toml \      # the old ledger's figures as of its cutoff
    --chart   charts/wallet-provider.toml \
    --report  /var/lib/mezgeb/shadow/$(date +%F).md \
    --metrics /var/lib/node_exporter/textfile/mezgeb_shadow.prom \
    --database-url "$MEZGEB_READONLY_DSN"
```

`--legacy` is produced by the old ledger: per-account normal-side balance and
posting count as of `as_of`, plus the fee-revenue total. The job reads Mezgeb
**as of that same cutoff** and classifies every difference. `--metrics` writes a
Prometheus textfile the node exporter picks up, which drives the dashboard and
the alerts. It exits non-zero if there is any discrepancy, so a scheduler can
page on the exit code as well as on the metric.

Discrepancy classes:

| Class | Means |
|---|---|
| `balance` | the two ledgers disagree on an account's balance |
| `count` | balances agree but the posting counts differ |
| `missing_in_new` | the old ledger has the account; Mezgeb has no activity for it by the cutoff |
| `only_in_new` | Mezgeb has activity the old ledger did not declare |
| `fee_total` | the fee-revenue totals (4010) differ |

## discrepancies

The comparison found at least one divergence. **Every discrepancy in the first
seven days must be triaged** — that is the step 3.16 exit gate.

1. Open the day's report (`--report`); the diverging-accounts table names each
   account and its class.
2. First rule out lag: confirm the cutoff is genuinely settled (the backlog for
   that window has drained — check the client's intent table has no unsent rows
   older than the cutoff). If it is not, re-run with an earlier `--as-of`.
3. Then classify the cause:
   - `missing_in_new` that persists past a settled cutoff — a shadow write was
     dropped or refused. Check the client's intent table for a `failed` row and
     the Mezgeb logs for a refusal (e.g. an invariant the history breaks, as in
     [historical replay](../migration/historical-replay.md)).
   - `only_in_new` — Mezgeb posted something the old ledger did not report;
     usually a double-write or a mapping that books an extra line. Review the
     mapping ([account-mapping](../migration/account-mapping.md)).
   - `balance`/`count`/`fee_total` — reconcile the account's history on both
     sides for the window; the entry-level difference is the lead.
4. Record the finding against the discrepancy (the 3.16 process). Do **not**
   "fix" Mezgeb by hand to make the number match — the discrepancy is evidence.

## comparison-stale

No comparison has been recorded for over two days: the nightly job has stopped.
A silent stall means a divergence could go unnoticed while shadow is live.

1. Check the scheduler (cron/systemd timer) that runs `shadow-compare`.
2. Run it by hand (command above) and confirm it writes the `--metrics` file.
3. Confirm the node exporter's textfile directory is the one the job writes to.

## Rolling back shadow mode

Shadow mode never touches the user path, so turning it off is a client-side flag
flip: stop the worker, and drain or discard the intent table ([client
integration](../migration/client-integration.md), ADR-0036 §6, phase 2). Mezgeb
keeps whatever it was shadow-written; truncate its dataset only if you intend to
re-backfill from scratch.
