ALTER TABLE seats ADD COLUMN travel_class text NOT NULL DEFAULT 'SL',
    ADD COLUMN tatkal_reserved boolean NOT NULL DEFAULT false,
    ADD CHECK (travel_class IN ('SL','2S','FC','3E','3A','2A','CC','EC','1A')),
    ADD CHECK (NOT tatkal_reserved OR rac_berth IS NULL);
ALTER TABLE bookings ADD COLUMN travel_class text NOT NULL DEFAULT 'SL',
    ADD COLUMN quota text NOT NULL DEFAULT 'GENERAL' CHECK (quota IN ('GENERAL','TATKAL'));
ALTER TABLE waitlist_entries ADD COLUMN travel_class text NOT NULL DEFAULT 'SL',
    ADD COLUMN quota text NOT NULL DEFAULT 'GENERAL' CHECK (quota IN ('GENERAL','TATKAL'));
CREATE INDEX waitlist_pool ON waitlist_entries(run_id, travel_class, quota, ticket)
    WHERE state='WAITING';
CREATE INDEX seat_class_pool ON seats(run_id, travel_class, tatkal_reserved, seat_no);

CREATE OR REPLACE FUNCTION stable_seat_layout() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF ROW(OLD.run_id,OLD.seat_no,OLD.rac_berth,OLD.rac_half,OLD.travel_class)
       IS DISTINCT FROM ROW(NEW.run_id,NEW.seat_no,NEW.rac_berth,NEW.rac_half,NEW.travel_class) THEN
       RAISE EXCEPTION 'seat identity, class and berth layout are immutable';
    END IF;
    RETURN NEW;
END $$;

CREATE TABLE tatkal_pools (
    run_id uuid NOT NULL REFERENCES train_runs(id),
    travel_class text NOT NULL CHECK (travel_class IN ('SL','2S','FC','3E','3A','2A','CC','EC')),
    from_stop integer NOT NULL CHECK (from_stop >= 0),
    to_stop integer NOT NULL CHECK (to_stop > from_stop),
    opens_at timestamptz NOT NULL,
    released_at timestamptz CHECK (released_at >= opens_at),
    PRIMARY KEY (run_id,travel_class)
);
CREATE TABLE tatkal_eligible_accounts (owner_id uuid PRIMARY KEY);

CREATE OR REPLACE VIEW active_waiters AS
    SELECT w.* FROM waitlist_entries w LEFT JOIN bookings b ON b.id=w.booking_id
    WHERE w.state='WAITING' OR (w.state='OFFERED' AND b.shared_berth AND b.state IN ('HELD','CONFIRMED'));

CREATE VIEW quota_inventory AS
    SELECT s.*, p.from_stop AS quota_from, p.to_stop AS quota_to, p.opens_at, p.released_at
    FROM seats s LEFT JOIN tatkal_pools p USING (run_id,travel_class);

-- Use a stable snapshot time within each seat or availability query.
CREATE FUNCTION quota_allows(
    is_tatkal boolean, released_at timestamptz, opens_at timestamptz,
    quota_from integer, quota_to integer, wanted text,
    journey_from integer, journey_to integer
) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT CASE wanted
      WHEN 'GENERAL' THEN NOT is_tatkal OR released_at IS NOT NULL
      WHEN 'TATKAL' THEN is_tatkal AND released_at IS NULL AND opens_at <= statement_timestamp()
                         AND journey_from >= quota_from AND journey_to <= quota_to
      ELSE false END
$$;
