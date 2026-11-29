ALTER TABLE run_stops ADD COLUMN departure_at timestamptz;

-- Use the start of the origin day as a conservative cutoff for legacy schedules.
CREATE FUNCTION booking_cutoff(run uuid, boarding integer) RETURNS timestamptz
LANGUAGE sql STABLE AS $$
    SELECT coalesce(s.departure_at, r.origin_date::timestamp AT TIME ZONE 'Asia/Kolkata')
    FROM train_runs r LEFT JOIN run_stops s ON s.run_id=r.id AND s.stop_index=boarding
    WHERE r.id=run
$$;

UPDATE bookings b SET expires_at=least(expires_at, booking_cutoff(run_id, from_stop))
WHERE state='HELD' AND expires_at>statement_timestamp();

CREATE OR REPLACE VIEW active_waiters AS
SELECT w.* FROM waitlist_entries w LEFT JOIN bookings b ON b.id=w.booking_id
WHERE booking_cutoff(w.run_id,w.from_stop)>statement_timestamp()
  AND (w.state='WAITING' OR (w.state='OFFERED' AND b.shared_berth AND b.state IN ('HELD','CONFIRMED')));

ALTER TABLE queue_entries ADD COLUMN travel_class text NOT NULL DEFAULT 'SL',
    ADD COLUMN quota text NOT NULL DEFAULT 'GENERAL';
ALTER TABLE payments DROP CONSTRAINT payments_state_check;
ALTER TABLE payments ADD CONSTRAINT payments_state_check
    CHECK (state IN ('PENDING','PAID','FAILED','REFUND_PENDING','REFUNDED','REVIEW_REQUIRED'));
CREATE INDEX payments_review_due ON payments(retry_after) WHERE state='REVIEW_REQUIRED';
CREATE INDEX queue_waiting_general ON queue_entries(run_id,ticket)
    WHERE expires_at IS NULL AND quota='GENERAL';
CREATE INDEX queue_waiting_tatkal ON queue_entries(run_id,travel_class,ticket)
    WHERE expires_at IS NULL AND quota='TATKAL';
CREATE INDEX payments_review_candidates ON payments(created_at)
    WHERE state='PENDING' AND charge_started_at IS NOT NULL;
