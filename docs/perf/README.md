# Performance

[Documentation](../README.md) · Decisions: [ADR-0022](../adr/0022-group-commit-batching.md), [ADR-0023](../adr/0023-hot-account-contention.md), [ADR-0025](../adr/0025-reporting-from-snapshots-and-read-replica.md)

The performance work for Phase 3: the targets and workload, the baselines each
plan was reviewed against, and the before/after measurements for the specific
contention and reporting changes. Design sketches record the approach before the
reference-hardware run; measurement docs record what the run showed.

## Targets and methodology

| Document | What it covers |
|---|---|
| [targets.md](targets.md) | Performance targets and the workload they are measured against (step 3.01) |
| [3.01-acceptance-status.md](3.01-acceptance-status.md) | Performance methodology — acceptance status (step 3.01) |
| [baseline-v2-provisional.md](baseline-v2-provisional.md) | Baseline-v2 (provisional) and the bottleneck evidence behind it (step 3.01) |
| [increment-1-validation.md](increment-1-validation.md) | Increment 1 — functional validation (step 3.01) |
| [increment-2-validation.md](increment-2-validation.md) | Increment 2 — functional validation (step 3.01) |

## Plan review and scope

| Document | What it covers |
|---|---|
| [3.02-plan-baselines.md](3.02-plan-baselines.md) | Plan-review baselines (step 3.02) |
| [3.02-scope.md](3.02-scope.md) | Indexing and query optimisation — scope (step 3.02) |

## Measurements

| Document | What it covers |
|---|---|
| [3.03-account-sharding-design.md](3.03-account-sharding-design.md) | Account sharding — design sketch (step 3.03) |
| [3.03-group-commit-measurement.md](3.03-group-commit-measurement.md) | Group commit — before/after measurement (step 3.03) |
| [3.05-reports-under-load.md](3.05-reports-under-load.md) | Reports under load — posting p99 regression (step 3.05) |
