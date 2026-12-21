-- Key revocation (step 3.12, ADR-0034): mark a signing key or an offline
-- issuer key compromised or retired, so it is no longer trusted (issuer keys
-- drop out of the published trust list) or used to sign (a revoked signing key
-- is refused before it signs a new checkpoint).
--
-- Both key tables are append-only (INV-9), guarded by mezgeb_reject_change():
-- no UPDATE, no DELETE, ever. Revocation is the one exception, so this
-- migration replaces each table's no-change trigger with one that allows a
-- single, one-way transition -- revoked_at going from NULL to a timestamp,
-- with every other column unchanged -- and still rejects anything else,
-- including un-revoking and DELETE. The key material itself stays immutable.
--
-- lock_timeout makes the ALTERs and the trigger swaps fail fast rather than
-- block behind a lock (ADR-0033 section 3). The column is nullable with no
-- default, so neither ALTER rewrites the table.
SET lock_timeout = '3s';

ALTER TABLE signing_keys ADD COLUMN revoked_at TIMESTAMPTZ;

ALTER TABLE offline_issuer_keys ADD COLUMN revoked_at TIMESTAMPTZ;

-- Both tables share the shape this checks (key_id, public_key, added_at,
-- revoked_at), so one function serves both.
CREATE FUNCTION mezgeb_allow_key_revocation() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE'
       AND OLD.revoked_at IS NULL
       AND NEW.revoked_at IS NOT NULL
       AND NEW.key_id IS NOT DISTINCT FROM OLD.key_id
       AND NEW.public_key IS NOT DISTINCT FROM OLD.public_key
       AND NEW.added_at IS NOT DISTINCT FROM OLD.added_at
    THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION
        '% on % is not allowed: a key is append-only but for a one-way revocation',
        TG_OP, TG_TABLE_NAME
        USING ERRCODE = 'MZ001';
END
$$;

DROP TRIGGER signing_keys_no_change ON signing_keys;

CREATE TRIGGER signing_keys_revocable
    BEFORE UPDATE OR DELETE ON signing_keys
    FOR EACH ROW EXECUTE FUNCTION mezgeb_allow_key_revocation();

DROP TRIGGER offline_issuer_keys_no_change ON offline_issuer_keys;

CREATE TRIGGER offline_issuer_keys_revocable
    BEFORE UPDATE OR DELETE ON offline_issuer_keys
    FOR EACH ROW EXECUTE FUNCTION mezgeb_allow_key_revocation();
