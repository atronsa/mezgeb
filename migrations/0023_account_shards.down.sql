-- Reverse 0023: restore the guard without the shard identity check, restore the
-- per-reference unique constraint, and drop the shard column. Rolling back with
-- sharded rows present (shard > 0) will fail on the unique constraint, which is
-- intended: a rollback is only meaningful before any account was sharded.

CREATE OR REPLACE FUNCTION mezgeb_accounts_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.id <> OLD.id
       OR NEW.code <> OLD.code
       OR NEW.sub_account IS DISTINCT FROM OLD.sub_account
       OR NEW.account_type <> OLD.account_type
       OR NEW.currency <> OLD.currency
       OR NEW.allow_negative <> OLD.allow_negative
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

ALTER TABLE accounts DROP CONSTRAINT accounts_reference_unique;
ALTER TABLE accounts ADD CONSTRAINT accounts_reference_unique
    UNIQUE NULLS NOT DISTINCT (code, sub_account);

ALTER TABLE accounts DROP COLUMN shard;
