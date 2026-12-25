# Game day

[Documentation](../README.md) · Step [4.01](../roadmap/phase-4-finalization/01-game-day.md)

Breaking the whole production-like system on purpose, and proving it recovers
correctly: clean verification, no acknowledged request lost, no duplicates, the
alert fired, the runbook worked.

| File | What |
|---|---|
| [plan.md](plan.md) | The game-day plan: steady-state hypothesis, blast radius, the failure catalogue, and the per-failure procedure and pass criteria |

The **run** is performed on the staging / reference environment
([`deploy/aws`](../../deploy/aws), [runbook](../runbooks/aws-reference-env.md)),
under production-shaped load, and its result is recorded as the game-day report
in [`docs/evidence/4.01-game-day.md`](../evidence/4.01-game-day.md). What can be
rehearsed on a laptop today — a Postgres crash under load, and the API-level
chaos of the outbox — already has harnesses: [`scripts/chaos.sh`](../../scripts/chaos.sh)
and [`scripts/chaos-api.sh`](../../scripts/chaos-api.sh).
