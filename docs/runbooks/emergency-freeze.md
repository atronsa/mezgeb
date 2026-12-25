# Runbook: emergency freeze — stop all postings safely

[Runbooks](README.md) · Step [4.03](../roadmap/phase-4-finalization/03-runbooks-and-readiness-review.md) · Related: [incident-response](incident-response.md), [tamper-evidence](tamper-evidence.md), [reconciliation](reconciliation.md)

**Use this when** money may be being booked wrongly and you must stop the
bleeding *now* — a suspected posting bug, a compromised client credential being
abused, a reconciliation break that is still growing, or a security incident —
and it is safer to halt than to keep serving.

Freezing is always safe: every posting is atomic ([1.09](../evidence/1.09-atomic-posting.md),
[invariants.md](../invariants.md)), so the ledger is consistent at every instant.
The worst case of a freeze is
refused requests, never a corrupt ledger. **When in doubt, freeze.**

## Decide which freeze

| Level | Stops | Leaves working | Use when |
|---|---|---|---|
| **A. Client freeze** (preferred) | all API access — postings **and** reads — for every client, including already-issued tokens | operator tools (they use the `mezgeb_admin`/`mezgeb_owner` DB roles, not client tokens); `verify`; reports run directly against the DB | the normal case: stop the money flow cleanly, clients get a clean auth refusal |
| **B. Database write-lock** (hard stop) | only **writes** by the service role `mezgeb_app` | all reads through the API; operator tools | the API or auth path itself is suspect, or you must keep reads serving |

Both are reversible and leave the ledger consistent. A is cleaner (clients get a
clean 401, not 500s); B is a blunt instrument for when you cannot trust the
application layer.

## A. Client freeze

Authentication requires the client to be `active` — this is checked both at
login **and** on every request that carries an existing token
(`credential_for_login`, `token_owner` in `crates/engine/src/clients.rs`). So
setting a client to `disabled` refuses it immediately, even mid-session. No
token needs to expire.

### Freeze

As an operator holding `mezgeb_admin`:

```sql
-- 1. Record exactly who is active now, so the thaw re-enables only these
--    (do not blindly re-enable clients that were already disabled).
SELECT id, name FROM clients WHERE status = 'active';   -- keep this list

-- 2. Freeze them all.
UPDATE clients SET status = 'disabled', disabled_at = clock_timestamp()
 WHERE status = 'active';
```

Or, for a single misbehaving client, prefer the CLI:
`mezgeb-cli client disable <name>`.

### Verify frozen

- A client request now fails authentication (401), including with a token that
  was valid a moment ago.
- No new rows appear: `SELECT max(created_at) FROM journal_entries;` stops
  advancing.
- `mezgeb-cli verify --full` and `verify --chain` are clean (they always should
  be; confirm it).
- The posting-throughput metric falls to zero; the freeze is visible on the
  dashboard ([observability](observability.md)).

### Thaw

Re-enable **only** the clients you froze (the list from step 1):

```sql
UPDATE clients SET status = 'active', disabled_at = NULL
 WHERE id IN ( <the ids you recorded> );
```

Then confirm a known-good client can post again, and that `verify` is still
clean. Clients resume on their own retries; because postings are idempotent,
retries of anything in flight at freeze time resolve to one entry
([ADR-0008](../adr/0008-idempotency-in-posting-transaction.md)).

## B. Database write-lock

If you cannot trust the application layer, stop writes at the database. As
`mezgeb_owner` (the role that granted them):

```sql
-- Freeze: the service role can no longer append to the journal.
REVOKE INSERT ON journal_entries, journal_lines FROM mezgeb_app;
```

Postings now error; reads continue. **Thaw** by restoring exactly those grants:

```sql
GRANT INSERT ON journal_entries, journal_lines TO mezgeb_app;
```

Confirm with `\dp journal_entries journal_lines` that `mezgeb_app` has `a`
(INSERT) again, that a known-good client can post, and that `verify` is clean.
Do not revoke more than INSERT: the service still needs SELECT, and the balance
updates it performs, to serve reads and to recover.

## After any freeze

1. Open an incident at the right severity ([incident-response](incident-response.md)).
2. Capture evidence **before** thawing: the signed checkpoint
   ([tamper-evidence](tamper-evidence.md)), a `verify --full`/`--chain` run, and
   the reconciliation state ([reconciliation](reconciliation.md)).
3. Only thaw once the cause is understood or contained; a freeze held an extra
   hour costs refused requests, a premature thaw can cost money.
4. Write the post-incident review.

## Quick reference

| Action | Command |
|---|---|
| Freeze all (clean) | `UPDATE clients SET status='disabled', disabled_at=clock_timestamp() WHERE status='active';` |
| Freeze one client | `mezgeb-cli client disable <name>` |
| Hard write-lock | `REVOKE INSERT ON journal_entries, journal_lines FROM mezgeb_app;` |
| Thaw (clean) | `UPDATE clients SET status='active', disabled_at=NULL WHERE id IN (...);` |
| Thaw write-lock | `GRANT INSERT ON journal_entries, journal_lines TO mezgeb_app;` |
| Prove consistent | `mezgeb-cli verify --full && mezgeb-cli verify --chain` |
