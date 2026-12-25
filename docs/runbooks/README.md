# Runbooks

[Documentation](../README.md)

Step-by-step procedures for operators: what to run, what a good result looks
like, and what to do when it is not. Each runbook names the code it drives
and the decision behind it.

| Runbook | When |
|---|---|
| [close-period.md](close-period.md) | Daily, to close the accounting period (step 2.05) |
| [clients-and-credentials.md](clients-and-credentials.md) | Onboarding a client, issuing, rotating and revoking credentials, a leaked secret (step 2.08) |
| [offline.md](offline.md) | Setting up offline payments: the issuer key, a client's tiers; freezing and revoking devices; checking escrow (step 2.11) |
| [tamper-evidence.md](tamper-evidence.md) | After every close, to publish the checkpoint; daily, to verify the chains; on a finding (step 2.09) |
| [reconciliation.md](reconciliation.md) | Daily, to import the bank statement and reconcile 1010, client caches and offline devices; resolving each kind of break (step 2.15) |
| [maintain-partitions.md](maintain-partitions.md) | Monthly, to create the coming months' table partitions ahead of the calendar (step 3.04) |
| [archive-partitions.md](archive-partitions.md) | Detaching a settled month to cheaper storage, and restoring it, with checksums (step 3.04) |
| [settlement.md](settlement.md) | Per cycle, to build merchant payouts and clear them against the bank's payout file (step 3.07) |
| [observability.md](observability.md) | When an alert fires: what each metric and alert means and how to resolve it; the stalled-worker exit-gate drill (step 3.09) |
| [disaster-recovery.md](disaster-recovery.md) | Restoring the ledger from backups and proving it with verify; point-in-time restore; the monthly restore drill (step 3.10) |
| [deploy.md](deploy.md) | Shipping a new version: the lock-safe-migration lint, the signed image, the health-gated blue/green deploy and rollback (step 3.11) |
| [key-rotation.md](key-rotation.md) | Rotating and (on compromise) revoking the signing key, the offline issuer key, API credentials and database passwords (step 3.12) |
| [shadow-mode.md](shadow-mode.md) | Running the nightly shadow comparison against a settled cutoff, and triaging each discrepancy class while Mezgeb shadows the old ledger (step 3.15) |
| [aws-reference-env.md](aws-reference-env.md) | Standing up the AWS reference/staging environment ([`deploy/aws`](../../deploy/aws)) so the parked RUNs and the Phase 3 exit gate can run: shadow run, rehearsal, restore and alert drills, zero-downtime-under-load (step 3.16) |
| [aws-bring-up-checklist.md](aws-bring-up-checklist.md) | The at-a-glance, tick-off run order for the AWS bring-up, mapped to the four Phase 3 gate conditions (shadow 14 days, performance, backups, alerts); companion to the reference-env runbook (step 3.16) |
| [emergency-freeze.md](emergency-freeze.md) | Stop all postings safely — a suspected posting bug, an abused credential, a growing break — by client freeze or a database write-lock, and thaw again (step 4.03) |
| [incident-response.md](incident-response.md) | When something is wrong in production: severity levels, roles, the detect→contain→recover→review loop, and which runbook owns which failure (step 4.03) |
