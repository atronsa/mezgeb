-- Generate a shadow-compare "legacy report" (the LegacyReport TOML that
-- `mezgeb-cli shadow-compare --legacy` reads) directly from the live Mezgeb
-- database, used by scripts/dry-run-3.16.sh.
--
-- It reproduces the engine's as-of logic (crates/engine/src/accounts.rs
-- totals_at / line_count_at, and fee_revenue over revenue accounts) for a
-- cutoff AFTER all activity — so "as of 2099" means "everything", and no
-- entry_seq boundary filtering is needed:
--   * balance  = the newest journal line's running totals per account, signed to
--                the account's normal side (debit-normal: debits-credits;
--                credit-normal: credits-debits), exactly as mezgeb_as_of does;
--   * entries  = the number of journal lines that touched the account;
--   * fee_revenue_total = net (credit-debit) over all revenue accounts.
--
-- Because the figures come from Mezgeb itself, comparing them back to Mezgeb is
-- a guaranteed-clean baseline: it proves the shadow-compare plumbing, classifier
-- and metrics/report output run end to end. The harness then perturbs the file
-- to prove a discrepancy is detected and classified.
--
-- Run with -tA (tuples-only + unaligned) so stdout is pure TOML. Do NOT add a
-- \pset meta-command here: psql echoes a confirmation line for it (e.g.
-- "Output format is unaligned.") which lands as line 1 and corrupts the TOML.
--   psql -U postgres -d mezgeb -tA -f scripts/shadow-legacy-from-db.sql > legacy.toml

WITH latest AS (
    SELECT DISTINCT ON (l.account_id)
           l.account_id, l.debits_after, l.credits_after
      FROM journal_lines l
     ORDER BY l.account_id, l.entry_seq DESC, l.line_no DESC
),
counts AS (
    SELECT account_id, count(*) AS n
      FROM journal_lines
     GROUP BY account_id
),
acct AS (
    SELECT
        a.code::text || coalesce(':' || a.sub_account, '') AS reference,
        CASE WHEN a.account_type IN ('asset', 'expense')
             THEN latest.debits_after - latest.credits_after
             ELSE latest.credits_after - latest.debits_after
        END AS balance,
        counts.n AS entries
      FROM accounts a
      JOIN latest ON latest.account_id = a.id
      JOIN counts ON counts.account_id = a.id
),
fee AS (
    SELECT coalesce(sum(CASE WHEN l.side = 'credit' THEN l.amount ELSE -l.amount END), 0) AS total
      FROM journal_lines l
      JOIN accounts a ON a.id = l.account_id
     WHERE a.account_type = 'revenue'
)
SELECT
    'as_of = "2099-12-31T00:00:00Z"' || E'\n'
    || 'fee_revenue_total = ' || (SELECT total FROM fee)::text || E'\n'
    || coalesce(
         string_agg(
             E'\n[[account]]\n'
             || 'reference = "' || reference || E'"\n'
             || 'balance = ' || balance::text || E'\n'
             || 'entries = ' || entries::text,
             '' ORDER BY reference
         ),
         ''
       )
FROM acct;
