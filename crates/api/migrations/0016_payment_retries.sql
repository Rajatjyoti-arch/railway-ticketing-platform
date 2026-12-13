-- Saturate at the largest backoff exponent. Existing attempts start at the
-- smallest delay without changing their outstanding leases or due times.
ALTER TABLE payments ADD COLUMN retry_count smallint NOT NULL DEFAULT 0
    CHECK (retry_count BETWEEN 0 AND 5);
