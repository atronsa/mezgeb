-- Account sharding (step 3.03, ADR-0023): a write-hot logical account may be
-- backed by N physical shard rows that share one (code, sub_account). The shard
-- number distinguishes them; shard 0 is the account exactly as it was before
-- sharding. This is scaffolding only: the column defaults to 0, so every
-- existing and every non-sharded account is shard 0 and behaves as today.
--
-- The logical non-negative floor (INV-8 evaluated across the SUM of a sharded
-- account's shards) is NOT part of this change. It is the one genuine semantic
-- change and is gated on the reference-hardware T1 run (ADR-0023); until then
-- no chart marks any account shardable, so the sum-floor case never arises.

ALTER TABLE accounts
    ADD COLUMN shard SMALLINT NOT NULL DEFAULT 0 CHECK (shard >= 0);

-- One row per (reference, shard) rather than per reference, so the N shards of
-- a sharded account can coexist. A non-sharded account is still exactly one row
-- (shard 0), so a duplicate reference is still rejected as before.
ALTER TABLE accounts DROP CONSTRAINT accounts_reference_unique;
ALTER TABLE accounts ADD CONSTRAINT accounts_reference_unique
    UNIQUE NULLS NOT DISTINCT (code, sub_account, shard);

-- The shard number is part of an account's fixed identity: it never changes.
CREATE OR REPLACE FUNCTION mezgeb_accounts_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.id <> OLD.id
       OR NEW.code <> OLD.code
       OR NEW.sub_account IS DISTINCT FROM OLD.sub_account
       OR NEW.account_type <> OLD.account_type
       OR NEW.currency <> OLD.currency
       OR NEW.allow_negative <> OLD.allow_negative
       OR NEW.shard <> OLD.shard
       OR NEW.created_at <> OLD.created_at THEN
        RAISE EXCEPTION 'account %: identity columns cannot change', OLD.id
            USING ERRCODE = 'MZ005';
    END IF;
    IF OLD.status = 'closed' AND NEW.status <> 'closed' THEN
        RAISE EXCEPTION 'account %: a closed account cannot reopen', OLD.id
            USING ERRCODE = 'MZ005';
    END IF;
    IF NEW.debits_total < OLD.debits_total OR NEW.credits_total < OLD.credits_total THEN
        RAISE EXCEPTION 'account %: totals can only increase', OLD.id
            USING ERRCODE = 'MZ005';
    END IF;
    RETURN NEW;
END
$$;
