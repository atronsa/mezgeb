# Backup & disaster-recovery configuration

Step [3.10](../../docs/roadmap/phase-3-scale-and-integration/10-backups-and-disaster-recovery.md) · Decision [ADR-0032](../../docs/adr/0032-backups-and-disaster-recovery.md) · Runbook [disaster-recovery.md](../../docs/runbooks/disaster-recovery.md)

pgBackRest with continuous WAL archiving and base backups to an **encrypted,
off-site** repository; disaster recovery is **cold point-in-time restore**,
proven correct by the ledger's own `verify`.

| File | Goes where | What |
|---|---|---|
| `pgbackrest.conf` | `/etc/pgbackrest/pgbackrest.conf` (primary + DR host) | Repository (S3, encrypted), retention, the `mezgeb` stanza. **No secrets** — the cipher pass and S3 credentials come from `PGBACKREST_*` env / secret manager. |
| `postgresql.backup.conf` | included from the primary's `postgresql.conf` | `wal_level`, `archive_mode`, `archive_command`, `archive_timeout`. |
| `mezgeb-restore-drill.service` / `.timer` | `/etc/systemd/system/` | The monthly restore drill. |

The scripts are [`scripts/restore-verify.sh`](../../scripts/restore-verify.sh)
(restore to a point in time and prove it) and
[`scripts/restore-drill.sh`](../../scripts/restore-drill.sh) (the monthly drill
wrapper).

## Secrets (never in git)

Provide these to pgBackRest through the environment or an `EnvironmentFile`:

- `PGBACKREST_REPO1_CIPHER_PASS` — the repository encryption passphrase.
- `PGBACKREST_REPO1_S3_KEY`, `PGBACKREST_REPO1_S3_KEY_SECRET` — or an instance
  role, so no keys are stored at all.

## First-time setup (on the primary)

```sh
# 1. Install the config and the archive settings, then reload PostgreSQL.
# 2. Create the stanza and take the first full backup.
pgbackrest --stanza=mezgeb stanza-create
pgbackrest --stanza=mezgeb --type=full backup
pgbackrest --stanza=mezgeb check        # confirms archiving + the repo
```

Schedule a weekly full and daily differential backup (cron or a timer). Recovery
and the drills are in the [DR runbook](../../docs/runbooks/disaster-recovery.md).
