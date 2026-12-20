# 0032. Backups and disaster recovery: pgBackRest with continuous WAL archiving to encrypted off-site storage; cold point-in-time restore proven by verify; a hot standby deferred

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-20 |
| Answers | Roadmap [3.10](../roadmap/phase-3-scale-and-integration/10-backups-and-disaster-recovery.md) (all sections); [ADR-0001](0001-separate-service-own-database.md) (one database); [ADR-0018](0018-tamper-evidence-and-signing.md) and [2.09](../roadmap/phase-2-operations-and-security/09-audit-logging.md) (checkpoints, chain verify); [1.13](../roadmap/phase-1-core-engine/13-balance-verification.md) (balance verify); [ADR-0031](0031-observability-pull-based-prometheus.md) (checkpoint-age metric) |
| Implemented in | 3.10 (backup config, restore-verify tooling, drill job, DR runbook); the timed drills run on the staging/reference environment |

## Context

"An untested backup is a hope, not a backup. Money data cannot be lost" (roadmap
§2). Two things follow. First, backups must be **continuous and off-site**, so a
loss of the primary loses at most a bounded window. Second, a restore must be
**proven correct**, not assumed — and this ledger can prove it, because it already
carries the machinery: balance verification ([1.13](../roadmap/phase-1-core-engine/13-balance-verification.md))
shows the stored balances equal the journal, and the hash chains and signed
checkpoints ([ADR-0018](0018-tamper-evidence-and-signing.md)) show the journal is
intact and matches a value fixed before the loss.

This is **one database** ([ADR-0001](0001-separate-service-own-database.md)), not
yet in production. The disaster-recovery posture chosen here is **cold
point-in-time restore** — the cheapest posture that still loses no acknowledged
data beyond a bounded window — with a hot standby deferred until an uptime SLA
requires it.

## Decision

### 1. pgBackRest, continuous WAL archiving plus base backups

PostgreSQL archives every WAL segment continuously (`archive_mode = on`,
`archive_command = pgbackrest ... archive-push`, with `archive_timeout` forcing a
segment switch on a short interval), and pgBackRest takes periodic base backups
(a weekly full, daily differentials). Together they allow recovery to any point in
time between the oldest retained backup and the last archived segment.

### 2. RPO: a bounded window, approaching zero; strict zero is the deferred standby

Recovery point: on a loss of the primary, everything up to the last **archived**
WAL is recoverable. The unarchived window is bounded by `archive_timeout` (target:
a few tens of seconds) and watched as archive lag. This is near-zero, not strictly
zero: a truly zero RPO for an acknowledged write needs **synchronous** replication
to a standby, which is the deferred HA work (§6). What makes this safe for a ledger
even so: the restore is **proven** (§4), so after any restore we know exactly which
entries survived — the signed checkpoint fixes the boundary, and nothing is lost
silently.

### 3. RTO: cold restore, target hours; a hot standby is deferred

Recovery time: on total loss, provision a new instance and run the restore (§4).
The target is **within four hours** at the current data size, to be confirmed and
tracked by the drills (§5). No streaming replica runs today. A **hot standby**
(fast failover, RTO in minutes; and, synchronous, RPO zero) is deferred.

- **Build the standby when** an uptime SLA is tighter than the cold RTO, or a
  requirement demands a strictly zero RPO. Until then the cost of a second live
  database is not justified for a pre-launch ledger.

### 4. A restore is proven correct by the ledger's own verify

The restore script (`scripts/restore-verify.sh`) does not just restore — it
**proves** the result, which is what makes the backup real (§2). In order:

1. `pgbackrest restore --type=time --target="<timestamp>"` into a fresh data
   directory, then start PostgreSQL and let recovery reach the target;
2. `mezgeb-cli verify --full` — the stored balances equal the journal (INV; it
   records a `verification_runs` row);
3. `mezgeb-cli verify --chain --checkpoints <dir>` — the hash chains are intact
   **and** match the signed checkpoints kept outside the database, so the restored
   journal is provably the same history that was checkpointed before the loss;
4. report the outcome and the elapsed time (the measured RTO).

A restore whose `verify` is not clean, or whose chain does not match the
checkpoint, is a **failed** restore, not a restore with a warning.

### 5. Encrypted, off-site, and drilled

- **Encrypted:** the pgBackRest repository uses repository cipher `aes-256-cbc`;
  the passphrase lives in the secret manager, never in the repo or the config in
  git. Backups never hold plaintext ledger data.
- **Off-site:** the repository is an object store in a different region (or
  provider) from the primary, so one site's loss does not take the backups with it.
- **Drilled:** a **monthly restore-drill job** runs `restore-verify.sh` against a
  throwaway instance and records the result and timing. Two successful timed drills
  are the step's acceptance (§7); a restore performed by following **only** the DR
  runbook is the exit gate (§10). These runs are performed on the staging/reference
  environment.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **pgBackRest, cold PITR** | Built-in repo encryption, parallel backup/restore, backup verification, clean PITR; off-site; cheapest posture | RTO in hours and RPO a bounded window — both improved only by the deferred standby |
| WAL-G | Simpler, cloud-native | Fewer built-in guarantees (encryption, verify, retention ergonomics); the roadmap names pgBackRest |
| Hot standby now | RTO minutes; synchronous gives RPO zero | Roughly doubles the database footprint and adds replication to operate — not justified pre-launch; deferred with a recorded trigger |
| Logical dumps (`pg_dump`) | Simple, portable | No point-in-time recovery, slow restore, no continuous archive — fails the RPO/RTO goals |
| Trust backups without restore tests | No drill cost | Exactly the "hope, not a backup" this step exists to refuse |

## Consequences

**Positive:** every acknowledged entry is recoverable to a bounded, monitored
window, off-site and encrypted; and a restore is **known** correct — proven by the
ledger's own balance verify and by matching the signed checkpoint — rather than
hoped. This is the cheapest posture that meets "money cannot be lost silently".

**Negative:** RTO is hours and RPO is the archive-lag window, not strictly zero;
both are improved only by the deferred synchronous standby. The drills must
actually run and be recorded each month, or the backup decays back into a hope.

**Makes out of date:** a `deploy/backup/` configuration appears; a
`scripts/restore-verify.sh` and a monthly drill job; a disaster-recovery runbook;
and the observability checkpoint-age / archive-lag signals ([ADR-0031](0031-observability-pull-based-prometheus.md))
take on a DR-monitoring role. Adding the standby later supersedes §2 and §3 with an
HA ADR.
