-- Partition maintenance helpers (step 3.04, ADR-0024). Documented in
-- docs/db-schema.md.
--
-- Monthly range partitioning needs a month's partition to exist before any row
-- lands in that month. These helpers create one partition on demand and ensure
-- the current month plus a few ahead; the ops maintenance job calls the second
-- on a schedule so a posting never meets a missing month (roadmap 3.04 §5).
-- Both are idempotent -- ensuring a partition that already exists is a no-op --
-- and SECURITY DEFINER so the scheduled job need not own CREATE on the schema.
--
-- Partition naming is deterministic: <parent>_YYYYMM. Every creator (this
-- migration, the conversion migrations, the ops job) uses these helpers, so the
-- names never diverge and ranges never overlap.

CREATE OR REPLACE FUNCTION mezgeb_ensure_month_partition(parent text, month timestamptz)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
DECLARE
    start_ts timestamptz := date_trunc('month', month);
    end_ts   timestamptz := date_trunc('month', month) + interval '1 month';
    part     text        := parent || '_' || to_char(date_trunc('month', month), 'YYYYMM');
BEGIN
    IF to_regclass(format('public.%I', part)) IS NULL THEN
        EXECUTE format(
            'CREATE TABLE public.%I PARTITION OF public.%I FOR VALUES FROM (%L) TO (%L)',
            part, parent, start_ts, end_ts
        );
    END IF;
END
$$;

CREATE OR REPLACE FUNCTION mezgeb_ensure_partitions_ahead(parent text, months integer)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
DECLARE
    base timestamptz := date_trunc('month', now());
    i    integer;
BEGIN
    FOR i IN 0..greatest(months, 0) LOOP
        PERFORM mezgeb_ensure_month_partition(parent, base + make_interval(months => i));
    END LOOP;
END
$$;
