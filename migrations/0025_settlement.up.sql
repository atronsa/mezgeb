-- Merchant settlement batches (step 3.07, ADR-0027). Documented in
-- docs/db-schema.md#merchant-settlement.
--
-- Settlement pays each merchant the balance it is owed (2030) on a cycle, as
-- holds through the withdrawal lifecycle (2.02). These tables record what the
-- builder did; the money itself lives in the journal. A batch is recorded
-- once, when its hold is placed, and only its status moves forward, once:
-- from held to sent, failed or returned. Its items never change.

-- One merchant's payout for one cycle. At most one per (merchant, cycle):
-- running the builder twice places no second hold.
CREATE TABLE settlement_batches (
    id           UUID        PRIMARY KEY,
    -- The merchant's 2030:merch-… account this batch pays.
    merchant     UUID        NOT NULL REFERENCES accounts (id),
    -- The settlement cycle, and the instant up to which the payable was
    -- computed (cycle - hold_back_days): history recorded after it rolls to
    -- the next cycle.
    cycle        DATE        NOT NULL,
    cutoff       TIMESTAMPTZ NOT NULL,
    -- The net the merchant was owed as of the cutoff, in minor units, always
    -- strictly positive: a zero or negative payable places no batch.
    payable      BIGINT      NOT NULL CHECK (payable > 0),
    currency     TEXT        NOT NULL REFERENCES currencies (code),
    -- The 2040:stl-… item this batch holds in, and the journal entry that
    -- placed the hold.
    stl_account  UUID        NOT NULL REFERENCES accounts (id),
    hold_entry   UUID        NOT NULL REFERENCES entry_ids (id),
    status       TEXT        NOT NULL DEFAULT 'held'
                 CHECK (status IN ('held', 'sent', 'failed', 'returned')),
    -- The entry that closed the batch: the payout (sent), the return before
    -- sending (failed) or the clawback after sending (returned).
    outcome_entry UUID       REFERENCES entry_ids (id),
    created_at   TIMESTAMPTZ NOT NULL,
    closed_at    TIMESTAMPTZ,

    UNIQUE (merchant, cycle),
    -- A held batch has no outcome; a closed one names the entry that closed
    -- it and when.
    CONSTRAINT settlement_batches_closed_how CHECK (
        (status = 'held') = (outcome_entry IS NULL)
        AND (status = 'held') = (closed_at IS NULL)
    )
);

CREATE INDEX settlement_batches_merchant ON settlement_batches (merchant, cycle);
CREATE INDEX settlement_batches_open ON settlement_batches (status, created_at)
    WHERE status = 'held';

-- The journal entries a batch's payable nets over: one row per merchant
-- posting (a payment, a refund) included, so a settlement statement can show
-- what the payout covers. Signed, in minor units: positive is owed to the
-- merchant (a credit to 2030), negative is owed back (a debit).
CREATE TABLE settlement_items (
    id           UUID        PRIMARY KEY,
    batch_id     UUID        NOT NULL REFERENCES settlement_batches (id),
    entry_id     UUID        NOT NULL REFERENCES entry_ids (id),
    line_no      SMALLINT    NOT NULL CHECK (line_no BETWEEN 0 AND 99),
    amount_minor BIGINT      NOT NULL CHECK (amount_minor <> 0),
    recorded_at  TIMESTAMPTZ NOT NULL,

    -- A merchant posting appears in at most one batch.
    UNIQUE (entry_id, line_no)
);

CREATE INDEX settlement_items_batch ON settlement_items (batch_id);

-- A batch is recorded once; only a held batch's status may move forward, and
-- then only its outcome fields change. Items never change.
CREATE FUNCTION mezgeb_settlement_batch_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'settlement_batches rows are never deleted' USING ERRCODE = 'MZ001';
    END IF;
    IF OLD.status <> 'held'
       OR (NEW.id, NEW.merchant, NEW.cycle, NEW.cutoff, NEW.payable, NEW.currency,
           NEW.stl_account, NEW.hold_entry, NEW.created_at)
          IS DISTINCT FROM
          (OLD.id, OLD.merchant, OLD.cycle, OLD.cutoff, OLD.payable, OLD.currency,
           OLD.stl_account, OLD.hold_entry, OLD.created_at) THEN
        RAISE EXCEPTION 'batch %: only a held batch''s status may move', OLD.id
            USING ERRCODE = 'MZ001';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER settlement_batches_guard
    BEFORE UPDATE OR DELETE ON settlement_batches
    FOR EACH ROW EXECUTE FUNCTION mezgeb_settlement_batch_guard();

CREATE TRIGGER settlement_items_no_change
    BEFORE UPDATE OR DELETE ON settlement_items
    FOR EACH ROW EXECUTE FUNCTION mezgeb_reject_change();

-- The service builds batches and records outcomes; it never changes a batch's
-- identity or its items through these grants, and never the ledger.
GRANT SELECT, INSERT ON settlement_batches, settlement_items TO mezgeb_app;
GRANT UPDATE (status, outcome_entry, closed_at) ON settlement_batches TO mezgeb_app;
GRANT SELECT ON settlement_batches, settlement_items TO mezgeb_readonly, mezgeb_verifier;
