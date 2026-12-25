# Runbook: stand up the AWS reference / staging environment

[Runbooks](README.md) · Infra: [`deploy/aws`](../../deploy/aws) · Steps
[3.16](../roadmap/phase-3-scale-and-integration/16-shadow-operation-and-phase-3-exit.md)
and the Phase 3 exit gate · ADRs
[0031](../adr/0031-observability-pull-based-prometheus.md) /
[0032](../adr/0032-backups-and-disaster-recovery.md) /
[0033](../adr/0033-deployment-and-ci-cd.md) /
[0034](../adr/0034-secrets-and-key-management.md)

This brings up the live environment the parked RUNs need: the 3.16 shadow run
and its 14-day clean window, the migration rehearsal (3.04), the million-event
run (3.06), the alert-firing drill (3.09), the restore drills (3.10) and the
zero-downtime-under-load demonstration (3.11).

Terraform does the infrastructure and the mechanical host groundwork. This
runbook is everything stateful or secret-bearing, which Terraform deliberately
does not touch. **Read [`deploy/aws/README.md`](../../deploy/aws/README.md)
first — especially the cost note.**

Conventions: `$DB` is the db host **private** IP, `$APP` the app host public IP,
`$ECR` the ECR repository URL, `$ENV` the environment name (default `staging`) —
all from `terraform output`. Region placeholders match the defaults.

---

## 1. Provision the infrastructure

```sh
cd deploy/aws
cp terraform.tfvars.example terraform.tfvars    # set operator_cidr + key_name
terraform init && terraform apply
terraform output                                 # IPs, $ECR, bucket, secret names
```

cloud-init then runs on both hosts (watch `/var/log/mezgeb-cloud-init.log`); it
ends by printing these same next steps.

## 2. Set the secret values

Nothing below is in git. Generate strong passwords and a real signing key, then
put them in the Secrets Manager containers Terraform created. Build each DSN
against `$DB` (the `mezgeb` database; roles from [`db/init`](../../db/init)):

```sh
PW_OWNER=$(openssl rand -base64 24); PW_APP=$(openssl rand -base64 24); PW_RO=$(openssl rand -base64 24)
put() { aws secretsmanager put-secret-value --secret-id "$ENV/$1" --secret-string "$2" >/dev/null; }

put db/owner-dsn    "postgres://mezgeb_owner:$PW_OWNER@$DB:5432/mezgeb"
put db/app-dsn      "postgres://mezgeb_app:$PW_APP@$DB:5432/mezgeb"
put db/readonly-dsn "postgres://mezgeb_readonly:$PW_RO@$DB:5432/mezgeb"
put pgbackrest/cipher-pass "$(openssl rand -base64 48)"

# A real Ed25519 signing key (NOT the published development key). Generate with
# the CLI, then store the hex it writes:
#   mezgeb-cli key generate --out signing.hex
put signing-key "$(cat signing.hex)" && shred -u signing.hex
```

Keep `PW_OWNER/PW_APP/PW_RO` for the next step, then discard them.

## 3. Finish the database host

SSH to the db host (`ssh admin@<db public ip>` or SSM). cloud-init has installed
PostgreSQL 18 + pgBackRest, mounted the data volume and written
`/etc/pgbackrest/pgbackrest.conf`. Now:

```sh
# 3a. Roles + database (once, as the cluster superuser). Apply db/init, then set
#     the three role passwords to match the DSNs from step 2.
sudo -u postgres psql -f /path/to/repo/db/init/01-roles.sql
sudo -u postgres psql -f /path/to/repo/db/init/02-verifier.sql
sudo -u postgres psql -f /path/to/repo/db/init/03-admin.sql
sudo -u postgres psql -c "ALTER ROLE mezgeb_owner    PASSWORD '<PW_OWNER>';" \
                     -c "ALTER ROLE mezgeb_app       PASSWORD '<PW_APP>';" \
                     -c "ALTER ROLE mezgeb_readonly  PASSWORD '<PW_RO>';"

# 3b. Load the cipher pass into the server's environment, then restart so
#     archive_command can reach the encrypted repo.
sudo systemctl start mezgeb-pgbackrest-env
sudo systemctl restart postgresql@18-main

# 3c. Create the stanza, take the first full backup, and confirm archiving.
sudo -u postgres pgbackrest --stanza=mezgeb stanza-create
sudo -u postgres pgbackrest --stanza=mezgeb --type=full backup
sudo -u postgres pgbackrest --stanza=mezgeb check
```

A clean `check` means WAL archiving and the repository both work. Schedule the
weekly full / daily differential and the monthly restore drill per the
[DR runbook](disaster-recovery.md).

## 4. Build, push and deploy the service

```sh
# 4a. Build the image in CI (preferred — it also emits the SBOM + signature,
#     ADR-0033 §2) or locally, and push by digest to $ECR.
docker build -t "$ECR:$(git rev-parse --short HEAD)" .
aws ecr get-login-password --region eu-west-1 | docker login --username AWS --password-stdin "${ECR%%/*}"
docker push "$ECR:$(git rev-parse --short HEAD)"
DIGEST=$(aws ecr describe-images --repository-name mezgeb/mezgeb-api \
  --image-ids imageTag=$(git rev-parse --short HEAD) --query 'imageDetails[0].imageDigest' --output text)
```

On the app host (repo synced there via `git clone`/`rsync`), export the DSNs and
signing key from Secrets Manager, then run migrations and the health-gated
blue/green deploy:

```sh
export MEZGEB_OWNER_URL=$(aws secretsmanager get-secret-value --secret-id "$ENV/db/owner-dsn"    --query SecretString --output text)
export MEZGEB_APP_URL=$(aws   secretsmanager get-secret-value --secret-id "$ENV/db/app-dsn"      --query SecretString --output text)
aws secretsmanager get-secret-value --secret-id "$ENV/signing-key" --query SecretString --output text > /etc/mezgeb/signing.hex
export MEZGEB_SIGNING_KEY_FILE=/etc/mezgeb/signing.hex

docker compose -f deploy/aws/files/proxy.compose.yaml up -d      # the proxy
scripts/deploy.sh --image "$ECR@$DIGEST"                         # migrate + blue/green + health gate + rollback
```

`deploy.sh` runs the expand-only migrations, starts the new colour beside any
old one, gates on `/readyz`, flips the proxy, and rolls back automatically if
readiness never goes green (ADR-0033 §5, [deploy runbook](deploy.md)). The
service reads `MEZGEB_METRICS_DATABASE_URL` (the readonly DSN) for the financial
metrics — set it in the colour's environment if you want them (ADR-0031).

## 5. Monitoring

```sh
GRAFANA_ADMIN_PASSWORD=<pick> docker compose -f deploy/monitoring/monitoring.compose.yaml up -d
```

Prometheus (`http://$APP:9090`) scrapes the live service through the proxy and
loads `observability/alerts/mezgeb.rules.yml`; Grafana (`http://$APP:3000`)
auto-loads the ledger and shadow dashboards. See the
[observability runbook](observability.md).

## 6. Verify the environment

- `curl -fsS http://$APP:8080/readyz` → ready (DB reachable, schema at head).
- `curl -fsS http://$APP:8080/metrics` → technical metrics (financial too if the
  readonly DSN is set).
- Prometheus **Targets** → `mezgeb-api` UP; Grafana dashboards render.
- `sudo -u postgres pgbackrest --stanza=mezgeb check` on the db host → clean.

## 7. Run the parked work and the exit gate

**First, for free, locally:** `scripts/dry-run-3.16.sh` rehearses the whole
3.16 machinery against the docker-compose stack — replay, verify, idempotency,
and the shadow-compare classifier — and writes the discrepancy/exception logs,
the verify output and the shadow report under `artifacts/dry-run-3.16/`. It does
**not** satisfy the gate (it is laptop hardware and a single run), but any real
bug in these paths surfaces there before a cent is spent on AWS.

With the environment live, run — each has its own runbook:

- **Shadow run (3.16):** schedule `mezgeb-cli shadow-compare` nightly
  ([shadow-mode runbook](shadow-mode.md)); triage every discrepancy to a root
  cause, add a regression test, and keep the log. Acceptance: **14 consecutive
  days with zero unexplained discrepancies.**
- **Migration rehearsal (3.04):** `mezgeb-bench rehearse` on this hardware; its
  duration is the real maintenance-window estimate.
- **Million-event run (3.06)** and **alert-firing drill (3.09).**
- **Restore drills (3.10):** two successful timed `restore-verify.sh` runs;
  the exit-gate restore follows **only** the [DR runbook](disaster-recovery.md).
- **Zero-downtime under load (3.11):** a `deploy.sh` cut-over under sustained
  traffic with no failed requests ([deploy runbook](deploy.md)).

**Phase 3 gate (ADR targets):** shadow clean 14 days · performance targets met ·
backups proven · alerts tested. When all four hold, tag `v0.9.0-rc-shadow`
(3.16 §4). Shadow mode continues through 4.01–4.04.

## 8. Teardown

```sh
cd deploy/aws && terraform destroy
```

To keep backup history and the registry across a teardown, exclude them:
`terraform destroy` then re-`apply`, or guard the bucket/ECR with `-target` /
`prevent_destroy`. The off-site bucket is the durable record; the hosts are
cattle.
