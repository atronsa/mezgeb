# Go / no-go criteria

[Release and go-live](README.md) · Step [4.04](../roadmap/phase-4-finalization/04-release-candidate.md) · Checklist: [strategies.md §5](../roadmap/strategies.md#5-production-readiness-checklist) · Readiness review: [4.03](../evidence/4.03-readiness-review.md)

The authoritative ledger is flipped to Mezgeb **only when every criterion below
is true**. Any single *no* is a no-go. This is a decision about evidence, not a
date; missing a target date is cheap, flipping on a wrong ledger is not.

## Hard gates (all must be *go*)

| # | Criterion | How it is shown | Owner |
|---|---|---|---|
| G1 | **Shadow mode ≥ 30 clean days** — zero unexplained discrepancies in the window | shadow dashboard + discrepancy log ([3.16](../roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md)) | Incident lead |
| G2 | **`verify` clean** — `--full` and `--chain` on the live ledger, matching the latest signed checkpoint | `mezgeb-cli verify`, [tamper-evidence](../runbooks/tamper-evidence.md) | Operator |
| G3 | **Final replay reconciles** — the latest legacy snapshot replays with every account matched or explained, fee totals match | [3.14](../evidence/3.14-historical-replay.md) on production data | Operator |
| G4 | **Backups proven** — two timed restore drills passed; RPO/RTO met | [disaster-recovery](../runbooks/disaster-recovery.md) drill records | Operator |
| G5 | **Game day passed** — no open critical follow-ups | [4.01](../evidence/4.01-game-day.md) report | Incident lead |
| G6 | **Performance targets met** — throughput/latency on the Zipf workload at target scale on reference hardware; 24h soak clean | bench + soak evidence ([3.03](../evidence/3.03-hot-accounts-and-contention.md)/3.16) | Operator |
| G7 | **Alerts tested** — every alert test-fired and linked to a working runbook | [3.09](../evidence/3.09-observability.md) drill | Operator |
| G8 | **Zero-downtime deploy + rollback demonstrated** under load | [deploy](../runbooks/deploy.md) evidence | Operator |
| G9 | **No open high/critical security finding**; secrets in a manager with tested rotation | [4.02](../evidence/4.02-security-assessment.md), [secrets.md](../security/secrets.md) | Security |
| G10 | **Rollback rehearsed twice** in staging (see [cutover-plan](cutover-plan.md)) | cutover rehearsal records | Incident lead |
| G11 | **A second operator** is trained and can follow the runbooks | tabletop sign-off ([4.03](../evidence/4.03-readiness-review.md)) | Incident lead |

## Decisions that must be *made* (go may be a written risk acceptance)

These need not be *done*, but the decision must be explicit and signed — a go
here can be "accepted in writing," not necessarily "completed":

| # | Decision | Default if not completed |
|---|---|---|
| D1 | **External security review** of the offline protocol and API | If not booked, a signed risk acceptance naming the residual risk ([4.02](../evidence/4.02-security-assessment.md)) |
| D2 | **Regulatory applicability** reviewed by a fintech legal advisor | Signed acknowledgement of the open regulatory questions ([regulatory.md](../regulatory.md)) |
| D3 | **Chart of accounts and posting rules** reviewed by an accountant | Signed acknowledgement that the review is outstanding |

## The decision

A go-live meeting records, for each criterion: **go / no-go**, the evidence
link, and the owner's name. The incident lead makes the final call and records
it. If all hard gates are *go* and every decision is made (done or
accepted-in-writing), it is **go**. Otherwise it is **no-go**, with the blocking
criteria listed and an owner and date against each.

The result is recorded in [4.04 evidence](../evidence/4.04-release-candidate.md).
Even on *go*, the flip follows the [cutover plan](cutover-plan.md), which keeps
the old ledger as the shadow so the decision stays reversible.
