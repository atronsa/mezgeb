# Runbook: incident response

[Runbooks](README.md) · Step [4.03](../roadmap/phase-4-finalization/03-runbooks-and-readiness-review.md) · Related: [emergency-freeze](emergency-freeze.md), [observability](observability.md), [disaster-recovery](disaster-recovery.md), [tamper-evidence](tamper-evidence.md)

What to do when something is wrong in production, so the response does not depend
on one person's memory at 3 a.m. An incident is any event that threatens the
ledger's correctness, its availability, or the confidentiality of its data.

> **Default bias:** for a ledger, a wrong number is worse than a missing one.
> If correctness is in doubt and you cannot quickly rule it out,
> [freeze](emergency-freeze.md) first and investigate second.

## Severity levels

| Sev | Meaning | Examples | Response |
|---|---|---|---|
| **SEV-1** | Money is or may be wrong; an invariant may be broken; data may be exposed | `verify` dirty; chain/checkpoint mismatch; a client can post as another; backups unrestorable | [Freeze](emergency-freeze.md) now. All hands. Notify stakeholders immediately. |
| **SEV-2** | Service down or failing, ledger integrity intact | API down, `/readyz` red; worker stalled; deploy wedged; archive-lag past RPO | Restore service by the matching runbook. Notify within the hour. |
| **SEV-3** | Degraded or at-risk, no user-visible loss | elevated latency/errors; partition maintenance overdue; a single client misbehaving | Fix in hours; no out-of-hours page. |
| **SEV-4** | Minor / cosmetic | a noisy alert, a doc error | Normal work queue. |

When unsure between two levels, take the higher one.

## Roles

Pre-launch this is a **solo** operator, which is itself a SEV risk the readiness
review records: one person cannot be on call permanently. Before go-live, at
least one more person must be able to follow these runbooks
([roadmap README](../roadmap/README.md#where-a-single-developer-will-struggle)).
During an incident, one
person holds each role (the same person may hold several when alone):

- **Incident lead** — decides severity, owns the timeline, calls freeze/thaw and
  go/no-go. The only one who declares the incident over.
- **Operator** — runs the commands (freeze, restore, deploy, verify).
- **Scribe** — keeps the timeline: every action, its time (UTC), and its result.
- **Comms** — tells stakeholders and, where owed, the affected clients.

## The loop: detect → triage → contain → recover → review

1. **Detect.** An alert fires ([observability](observability.md)) or a report
   comes in. Acknowledge it. Note the time.
2. **Triage.** Assign a severity. State the **steady-state hypothesis** you are
   trying to restore (see [game-day plan](../game-day/plan.md)): `/readyz` 200,
   `verify` clean, acknowledged requests durable, flow moving.
3. **Contain.** Stop it getting worse. For anything touching correctness or a
   compromised credential, [freeze](emergency-freeze.md). For a bad deploy,
   [roll back](deploy.md). For a leaked secret, [rotate/revoke](key-rotation.md).
4. **Recover.** Follow the one runbook that owns the failure (table below).
   **Capture evidence before you change state** you cannot get back: a signed
   checkpoint, a `verify --full`/`--chain` run, the reconciliation state.
5. **Verify recovery.** All four steady-state signals hold again. Only then does
   the lead declare the incident resolved.
6. **Review.** Within a few working days, hold a blameless post-incident review.

## Which runbook owns which failure

| Symptom | Runbook |
|---|---|
| `verify` dirty / chain or checkpoint mismatch | [tamper-evidence](tamper-evidence.md) → if unresolved, [disaster-recovery](disaster-recovery.md) |
| Data loss / need point-in-time restore | [disaster-recovery](disaster-recovery.md) |
| Must stop postings now | [emergency-freeze](emergency-freeze.md) |
| Bad release in production | [deploy](deploy.md) (rollback) |
| Leaked / compromised secret or key | [key-rotation](key-rotation.md) |
| Alert firing — what it means | [observability](observability.md) |
| Reconciliation break growing | [reconciliation](reconciliation.md) |
| Offline conflict / dispute / escrow | [offline](offline.md) |
| Period won't close | [close-period](close-period.md) |
| Partitions missing / disk pressure | [maintain-partitions](maintain-partitions.md), [archive-partitions](archive-partitions.md) |
| Merchant payout wrong | [settlement](settlement.md) |

## Communication

- **SEV-1/2:** notify stakeholders at declaration, not at resolution. Say what is
  affected, what you are doing, and when you will next update — then update on
  that cadence even if nothing has changed.
- **Clients:** where an acknowledged request's outcome is in doubt, tell the
  affected client; idempotency makes a retry safe, so the guidance is usually
  "retry with the same key."
- **Security incidents:** follow [SECURITY.md](../../SECURITY.md) for disclosure;
  keep details private until a fix is released.

## Post-incident review

Blameless, and written down. Cover: the timeline; the root cause (not the
trigger — the cause); every steady-state check at recovery; what detection and
recovery actually took versus target; and **action items with owners**. A review
without a follow-up that prevents recurrence is not finished. For a game-day
failure, use the [follow-up template](../game-day/plan.md#follow-up-issue-template).

## Timeline template

```
INCIDENT <id> — SEV-<n> — <one-line title>
Detected:  <UTC>  by <alert/report>
Declared:  <UTC>  lead=<name> sev=<n>
<UTC> <action> -> <result>
<UTC> contained (froze / rolled back / rotated)
<UTC> evidence captured (checkpoint, verify, recon)
<UTC> recovered; four steady-state checks green
Resolved:  <UTC>  by <name>
Root cause: <...>
Follow-ups: <id> <owner> <due>
```
