-- Restore the plain append-only triggers, then drop the revocation function
-- and the columns. Dropping the columns needs the revocable triggers gone
-- first, since they reference revoked_at.
DROP TRIGGER offline_issuer_keys_revocable ON offline_issuer_keys;

CREATE TRIGGER offline_issuer_keys_no_change
    BEFORE UPDATE OR DELETE ON offline_issuer_keys
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();

DROP TRIGGER signing_keys_revocable ON signing_keys;

CREATE TRIGGER signing_keys_no_change
    BEFORE UPDATE OR DELETE ON signing_keys
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();

DROP FUNCTION mezgeb_allow_key_revocation();

ALTER TABLE offline_issuer_keys DROP COLUMN revoked_at;

ALTER TABLE signing_keys DROP COLUMN revoked_at;
