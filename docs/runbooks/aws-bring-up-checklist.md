# Checklist: AWS reference-env bring-up → Phase 3 gate

[Runbooks](README.md) · Procedure: [aws-reference-env.md](aws-reference-env.md) ·
Infra: [`deploy/aws`](../../deploy/aws) · Gate:
[3.16](../roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md)

This is the at-a-glance, tick-off **run order** for closing the four Phase 3
gate conditions (3.16 §10). The detailed commands live in the
[reference-env runbook](aws-reference-env.md); this page is the tracker and the
gate mapping. Each parked run is tagged with the gate condition it satisfies:

- **[G1]** shadow clean 14 days
- **[G2]** performance targets met
- **[G3]** backups proven
- **[G4]** alerts tested

> **Spend starts only at the `terraform apply` line.** Everything above it is
> free. Read [`deploy/aws/README.md`](../../deploy/aws/README.md) — especially
> the cost note (~$230+/month continuous) — before that line.

---

## Pre-flight — one-time, **$0**, before touching the account

- [ ] (Optional) Fully restart the editor so `terraform` / `aws` resolve by bare name; full exe paths work meanwhile
- [ ] Create an IAM user with MFA (not root) for provisioning; `aws configure` (or SSO) with its keys
- [ ] Create an EC2 key pair in `region` → note its `key_name`
- [ ] Get your public IP for `operator_cidr`
- [ ] `cp terraform.tfvars.example terraform.tfvars`; set `operator_cidr`, `key_name`, **and `budget_alert_emails`** (arms the early-spend alarm)
- [ ] `terraform init` → `terraform plan` (free; review — nothing is created)
- [ ] **Decision point:** confirm you are ready to spend (tied to the AWS Activate credits plan)

## Free rehearsal — **$0**, catch bugs before spending

- [ ] `scripts/dry-run-3.16.sh` against docker-compose → replay + verify + idempotency + shadow-compare all clean. Does **not** satisfy the gate (laptop, single run); surfaces real bugs in these paths first.

## Phase A — Provision *(spend begins here)*

- [ ] `terraform apply` → `terraform output` (capture `$DB`, `$APP`, `$ECR`, bucket, secret names)
- [ ] Watch `/var/log/mezgeb-cloud-init.log` on both hosts until groundwork completes

## Phase B — Make it real (stateful / secret-bearing; Terraform does not do this)

- [ ] Set the six Secrets Manager values (DSNs, pgBackRest cipher pass, a **real** Ed25519 signing key — not the published dev key)
- [ ] DB host: apply [`db/init`](../../db/init) roles, set role passwords to match the DSNs, load the cipher env, restart PostgreSQL
- [ ] **[G3]** `pgbackrest stanza-create` → first full backup → `check` clean (WAL archiving + off-site repo both work)
- [ ] Build image → push to `$ECR` by digest → `scripts/deploy.sh` (migrate + health-gated blue/green)
- [ ] **[G4]** Bring up Prometheus + Grafana (loads `observability/alerts/mezgeb.rules.yml`)

## Phase C — Verify live

- [ ] `/readyz` ready · `/metrics` serving · Prometheus target `mezgeb-api` UP · Grafana dashboards render · `pgbackrest check` clean

## Phase D — The parked runs = the gate

- [ ] **[G2]** 3.01 official baseline-v2 + reproducibility <10% across 3 runs + 1-hour T1 soak *(on pinned instance sizes — shrink only for smoke tests, restore for any numbers you will quote)*
- [ ] **[G2]** 3.02 latency-target acceptance
- [ ] **[G2]** 3.03 §7 Zipf acceptance + the gated INV-8 Σ-shards floor + choice of N + the T1 run
- [ ] **[G3]** 3.10 two timed `restore-verify.sh` runs + the exit-gate restore, per the [DR runbook](disaster-recovery.md)
- [ ] **[G4]** 3.09 alert-firing drill + stalled-worker drill, per the [observability runbook](observability.md)
- [ ] **[G1]** 3.16 schedule nightly `mezgeb-cli shadow-compare` ([shadow-mode runbook](shadow-mode.md)); triage each discrepancy → root cause + regression test; **14 consecutive clean days** *(also needs a real client's live traffic to shadow)*
- [ ] *(also-while-you're-here — step acceptances, not in the four-item gate)* 3.04 migration rehearsal (real maintenance-window estimate) · 3.06 1M-event zero-loss run · 3.11 zero-downtime deploy under load ([deploy runbook](deploy.md))

## Close Phase 3

- [ ] All four gate conditions hold → **tag `v0.9.0-rc-shadow`** (milestone M3). Shadow mode continues through 4.01–4.04.

## Cost control — throughout

- [ ] Budget alarm armed before `apply`
- [ ] `terraform destroy` between runs (keep the backup bucket + ECR with `-target` to preserve history)
- [ ] Hosts not left up 24/7 beyond the 14-day shadow window

---

## Critical-path note

**[G2], [G3] and [G4]** are self-contained drills: runnable in a single
environment window as soon as the env is live and you can drive synthetic or
benchmark load — no external party needed, completable in days.

**[G1]** is the long pole: 14 consecutive clean days, and it additionally needs
a **real client's live traffic** to shadow. Standing up AWS starts that clock;
it does not finish it.

Fastest sequence: **free dry-run → `apply` → G3/G4 drills → G2 perf runs → start
the G1 shadow clock**, which then runs for its 14 days.
