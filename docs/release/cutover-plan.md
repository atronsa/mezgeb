# Cutover plan

[Release and go-live](README.md) · Step [4.04](../roadmap/phase-4-finalization/04-release-candidate.md) · Depends on: [go/no-go](go-no-go.md), [shadow mode](../migration/shadow-mode.md), [client integration](../migration/client-integration.md) ([ADR-0036](../adr/0036-client-integration-and-account-mapping.md))

How the authoritative ledger is flipped from the old system to Mezgeb — and,
just as important, how it is flipped **back**. The design goal is that going
live is reversible: the old ledger does not disappear at cutover, it becomes the
shadow, so a rollback is a flag flip, not a data migration.

**Precondition:** every hard gate in [go/no-go](go-no-go.md) is *go*, and the
rollback below has been **rehearsed twice in staging** (criterion G10).

## The flag

The client ([ADR-0036](../adr/0036-client-integration-and-account-mapping.md))
chooses the authoritative ledger behind a feature flag, with the other ledger
written as the shadow through the intent table and worker:

| Phase | Authoritative | Shadow (async, non-blocking) |
|---|---|---|
| Before cutover | **Old ledger** | Mezgeb ([shadow mode](../migration/shadow-mode.md)) |
| After cutover | **Mezgeb** | Old ledger |
| After rollback | **Old ledger** | Mezgeb |

Because the shadow write is asynchronous and idempotent, neither flip changes
the user path's latency or risks a double-post.

## Cutover, step by step

1. **Freeze window.** Announce a short maintenance window. At its start, bring
   postings to a controlled stop so the two ledgers reach a clean, comparable
   boundary — on the Mezgeb side, [emergency-freeze](../runbooks/emergency-freeze.md)
   (client freeze) if needed; on the client side, pause new postings per the
   client's own runbook. Let the shadow backlog drain to zero.
2. **Final replay check.** With both ledgers quiescent, run the final
   reconciliation as of the freeze boundary: `mezgeb-cli shadow-compare` (and, if
   a fresh snapshot is used, `mezgeb-cli import` then compare) — **zero
   unexplained discrepancies**, `verify --full` and `verify --chain` clean,
   fee totals matching. A discrepancy here is a **stop**: abort the cutover and
   stay on the old ledger. Capture a signed checkpoint as the cutover boundary.
3. **Flip the flag.** Switch the client's authoritative-ledger flag to Mezgeb.
   Thaw ([emergency-freeze](../runbooks/emergency-freeze.md) thaw) and resume
   postings. Mezgeb is now the system of record.
4. **Old ledger becomes the shadow.** The client now shadow-writes each posting
   to the **old** ledger. Keep the shadow comparison running in this direction,
   so any divergence after the flip is caught exactly as before — this is what
   makes rollback safe for as long as you keep it.
5. **Watch.** Through the hypercare window, watch `/readyz`, the posting error
   rate, `verify`, the shadow comparison and the alerts
   ([observability](../runbooks/observability.md)). Steady state is the same four
   signals as the [game-day plan](../game-day/plan.md).

## Rollback

Roll back if, within the hypercare window, any **rollback trigger** fires:

- `verify --full` or `verify --chain` dirty, or a checkpoint mismatch;
- the shadow comparison shows an **unexplained** discrepancy against the old
  ledger (acknowledged money differs);
- a sustained posting-error rate or a correctness alert that cannot be resolved
  quickly;
- any SEV-1 for which the fix is not immediate ([incident-response](../runbooks/incident-response.md)).

Procedure (the mirror of cutover, rehearsed twice):

1. Freeze postings; let the (now old-ledger) shadow backlog drain.
2. Confirm the old ledger is consistent as of the boundary.
3. Flip the flag back to the old ledger as authoritative.
4. Mezgeb returns to being the shadow.
5. Thaw. Open a SEV incident and a post-incident review; do not re-attempt
   cutover until the trigger's root cause is fixed and re-rehearsed.

Rollback is only safe while the old ledger is still being kept as the shadow, so
**do not decommission the old ledger** until a decision — recorded, after a
defined clean period on Mezgeb — says the rollback option is no longer needed.

## Rehearsal (acceptance, G10)

Rehearse the full cutover **and** the rollback **twice** in staging, under
production-shaped load, recording for each: the freeze-to-flip time, the final
replay-check result, steady state after the flip, a deliberately triggered
rollback, and steady state after the rollback. Record the rehearsals in
[4.04 evidence](../evidence/4.04-release-candidate.md).
