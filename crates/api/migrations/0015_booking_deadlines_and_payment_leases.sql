-- Use the latest bookable boarding point within the sale's route interval.
CREATE FUNCTION last_boarding_cutoff(run uuid, first_stop integer, end_stop integer)
RETURNS timestamptz LANGUAGE sql STABLE AS $$
    SELECT greatest(max(s.departure_at),
        CASE WHEN count(s.departure_at) < coalesce(end_stop, r.stop_count-1)-first_stop
            THEN r.origin_date::timestamp AT TIME ZONE 'Asia/Kolkata' END)
    FROM train_runs r LEFT JOIN run_stops s ON s.run_id=r.id
        AND s.stop_index>=first_stop AND s.stop_index<coalesce(end_stop,r.stop_count-1)
    WHERE r.id=run
    GROUP BY r.id
$$;

UPDATE bookings SET expires_at=least(expires_at,booking_cutoff(run_id,from_stop))
WHERE state='HELD' AND expires_at>statement_timestamp();
CREATE INDEX bookings_held_boarding ON bookings(run_id,from_stop) WHERE state='HELD';

ALTER TABLE waitlist_entries ADD COLUMN boarding_deadline timestamptz;
UPDATE waitlist_entries SET boarding_deadline=booking_cutoff(run_id,from_stop);

CREATE FUNCTION set_waitlist_deadline() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.boarding_deadline := booking_cutoff(NEW.run_id,NEW.from_stop);
    RETURN NEW;
END $$;
CREATE TRIGGER waitlist_deadline BEFORE INSERT ON waitlist_entries
FOR EACH ROW EXECUTE FUNCTION set_waitlist_deadline();
ALTER TABLE waitlist_entries ALTER COLUMN boarding_deadline SET NOT NULL;

-- Take the train lock before updating any dependent rows.
CREATE OR REPLACE FUNCTION validate_run_stop() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE stops integer;
BEGIN
    SELECT stop_count INTO STRICT stops FROM train_runs WHERE id=NEW.run_id FOR UPDATE;
    IF NEW.stop_index>=stops THEN RAISE EXCEPTION 'station index outside route'; END IF;
    IF TG_OP='UPDATE' AND ROW(OLD.run_id,OLD.stop_index,OLD.station_code)
       IS DISTINCT FROM ROW(NEW.run_id,NEW.stop_index,NEW.station_code)
       THEN RAISE EXCEPTION 'published station identities are immutable'; END IF;
    RETURN NEW;
END $$;

-- Existing promises can shorten when a timetable is corrected.
CREATE FUNCTION shorten_boarding_deadlines() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE cutoff timestamptz;
BEGIN
    SELECT coalesce(NEW.departure_at, origin_date::timestamp AT TIME ZONE 'Asia/Kolkata')
        INTO STRICT cutoff FROM train_runs WHERE id=NEW.run_id;
    UPDATE bookings SET expires_at=cutoff
        WHERE run_id=NEW.run_id AND from_stop=NEW.stop_index AND state='HELD' AND expires_at>cutoff;
    UPDATE waitlist_entries SET boarding_deadline=cutoff
        WHERE run_id=NEW.run_id AND from_stop=NEW.stop_index
            AND state IN ('WAITING','OFFERED') AND boarding_deadline>cutoff;
    RETURN NEW;
END $$;
CREATE TRIGGER boarding_deadlines AFTER INSERT OR UPDATE OF departure_at ON run_stops
FOR EACH ROW EXECUTE FUNCTION shorten_boarding_deadlines();

CREATE OR REPLACE VIEW active_waiters AS
SELECT w.* FROM waitlist_entries w LEFT JOIN bookings b ON b.id=w.booking_id
WHERE w.boarding_deadline>statement_timestamp()
  AND (w.state='WAITING' OR (w.state='OFFERED' AND b.shared_berth AND b.state IN ('HELD','CONFIRMED')));

CREATE VIEW waitlist_statuses AS
SELECT id,ticket,owner_id,idempotency_key,run_id,from_stop,to_stop,passengers,accept_rac,travel_class,quota,booking_id,
    CASE WHEN state='WAITING' AND boarding_deadline<=statement_timestamp() THEN 'EXPIRED'
         ELSE state END AS state
FROM waitlist_entries;

ALTER TABLE payments ADD COLUMN lease_token uuid, ADD COLUMN lease_until timestamptz;
CREATE INDEX payments_due ON payments(retry_after,attempt_id)
    WHERE state IN ('PENDING','REFUND_PENDING','REVIEW_REQUIRED');
CREATE INDEX payment_inbox_attempt_pending ON payment_inbox(attempt_id) WHERE processed_at IS NULL;
-- The new dispatch index serves active and review states together.
DROP INDEX payments_work;
DROP INDEX payments_review_due;
DROP INDEX payments_review_candidates;
