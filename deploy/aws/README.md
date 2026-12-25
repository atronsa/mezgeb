# AWS reference / staging environment (Terraform)

Step [3.16](../../docs/roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md)
and the Phase 3 exit gate need a **live environment on pinned reference
hardware**: that is where the parked RUNs land — the 3.16 shadow run and its
14-day clean window, the [3.04](../../docs/roadmap/phase-3-scale-and-integration/04-partitioning-and-archival.md)
migration rehearsal, the [3.06](../../docs/roadmap/phase-3-scale-and-integration/06-transactional-outbox.md)
million-event run, the [3.09](../../docs/roadmap/phase-3-scale-and-integration/09-observability.md)
alert-firing drill, the [3.10](../../docs/roadmap/phase-3-scale-and-integration/10-backups-and-disaster-recovery.md)
restore drills and the [3.11](../../docs/roadmap/phase-3-scale-and-integration/11-deployment-and-ci-cd.md)
zero-downtime-under-load demonstration.

This directory is the infrastructure for that environment, as code. It
**provisions nothing by itself** — you apply it with your own AWS credentials
when you are ready (see the cost note). The provisioning-and-bring-up procedure
is the runbook: [`docs/runbooks/aws-reference-env.md`](../../docs/runbooks/aws-reference-env.md).

## What it builds

Topology is fixed by the ADRs, not chosen here:

| Resource | Why | ADR |
|---|---|---|
| VPC + one public subnet, tight security groups | Isolated network; DB reachable only from the app host | — |
| **db** EC2 host — self-managed PostgreSQL 18 + pgBackRest, dedicated gp3 volume | `archive_command = pgbackrest archive-push` needs a native server; **RDS cannot run pgBackRest**, which would orphan the 3.10 DR tooling | [0032](../../docs/adr/0032-backups-and-disaster-recovery.md) |
| **app** EC2 host — Docker, nginx blue/green proxy, Prometheus + Grafana | Runs `scripts/deploy.sh`'s health-gated colour swap and the pull-based scrape | [0033](../../docs/adr/0033-deployment-and-ci-cd.md) §5, [0031](../../docs/adr/0031-observability-pull-based-prometheus.md) |
| **S3 bucket in `backup_region`** (≠ `region`), encrypted, versioned, TLS-only | The off-site pgBackRest repository | [0032](../../docs/adr/0032-backups-and-disaster-recovery.md) §5 |
| **ECR** repo, immutable tags, scan-on-push | The one signed image, promoted by digest | [0033](../../docs/adr/0033-deployment-and-ci-cd.md) §1 |
| **Secrets Manager** containers (DSNs, pgBackRest cipher pass, signing key) | No secret in git or in the image; hosts read via instance role | [0034](../../docs/adr/0034-secrets-and-key-management.md) |
| IAM instance roles (S3 backup, Secrets Manager read, ECR pull) + SSM core | Least privilege; no static keys on the hosts | [0034](../../docs/adr/0034-secrets-and-key-management.md) |

```
              operator_cidr
                   │ 8080 / 22 / 9090 / 3000
          ┌────────▼─────────┐         ┌───────────────────┐
          │  app host        │  5432   │  db host          │
          │  nginx proxy     ├────────►│  PostgreSQL 18    │
          │  mezgeb-api b/g  │         │  pgBackRest       │
          │  Prometheus+Graf │         └─────────┬─────────┘
          └────────┬─────────┘                   │ archive-push (TLS, cross-region)
                   │ pull image                   ▼
                 ECR  ◄── CI push          S3 bucket (backup_region, encrypted)
```

## Terraform does vs. you do

**Terraform (this directory):** the network, both hosts, the data volume, ECR,
the S3 repository bucket, the Secrets Manager *containers*, the IAM roles, and —
via cloud-init — the mechanical, secret-free host groundwork (packages, Docker,
the PostgreSQL + pgBackRest install, the volume mount, the rendered
`pgbackrest.conf`, the ECR login helper).

**You, by the runbook** (anything stateful or secret-bearing): set the real
secret values; create the DB roles from [`db/init`](../../db/init) and set their
passwords; `stanza-create` and the first backup; run migrations; push the first
image to ECR; bring up the proxy and monitoring; run `deploy.sh`; then start the
shadow run and the drills.

cloud-init writes its log to `/var/log/mezgeb-cloud-init.log` on each host and
ends by printing the next runbook steps.

## Cost — read before `apply`

This is **not free**, and the [AWS Activate plan](../../docs/) is to run paid AWS
only once the mezgeb.io site is live and the $1,000 Activate credits land. Rough
on-demand estimate in `eu-west-1`, running continuously:

| Item | Monthly (approx., USD) |
|---|---|
| db `m6i.xlarge` | ~140 |
| app `m6i.large` | ~70 |
| EBS (100 GB + 50 GB gp3) | ~12 |
| S3 backups + cross-region transfer | a few $, grows with history |
| Secrets Manager (6 secrets) | ~2.40 |
| **Total** | **~230+/month continuous** |

**Arm the budget guardrail before any paid run.** Set `budget_alert_emails`
(and optionally `budget_monthly_limit` / `budget_early_alert_amount`) in
`terraform.tfvars`: `budgets.tf` then creates a monthly AWS Budget that emails
you at a low absolute figure (default $2, to catch spend before the Activate
credits land), at 80% actual and at 100% forecast. Budget data can lag ~24h, so
it is a backstop, not a kill switch — pair it with `terraform destroy` between
runs.

A 14-day shadow window plus drills does not need the hosts up 24/7 beyond the
window — `terraform destroy` tears the whole environment down between runs, and
the backup bucket + ECR can be kept with `-target` if you want history to
survive a teardown. Shrink `db_instance_type`/`app_instance_type` for a cheap
smoke test; restore the pinned sizes for any run whose **numbers** you will
quote (ADR-0024: absolute figures only mean something on fixed hardware).

## Prerequisites

- Terraform ≥ 1.6 and AWS credentials (`aws configure` / `AWS_PROFILE`) for an
  account with permission to create the resources above.
- An existing EC2 key pair in `region` (`key_name`).
- Your public IP for `operator_cidr`.

## Use

```sh
cd deploy/aws
cp terraform.tfvars.example terraform.tfvars   # edit operator_cidr + key_name
terraform init
terraform plan        # review — nothing is created yet
terraform apply       # creates the environment
terraform output      # IPs, ECR URL, bucket, secret names
```

Then follow [`docs/runbooks/aws-reference-env.md`](../../docs/runbooks/aws-reference-env.md)
to bring the service up and start the shadow run. To tear it down:
`terraform destroy`.

## Production hardening (out of scope here, noted for later)

- Move the db host to a **private** subnet with Secrets Manager / ECR interface
  endpoints (no public IP); front the app with an ALB and TLS instead of exposing
  `:8080`.
- Put Terraform **state** in the S3 backend stub in `versions.tf`.
- Add the deferred **hot standby** (ADR-0032 §6) when an uptime SLA requires it.
