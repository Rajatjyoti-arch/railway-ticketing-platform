-- Normal seats belong to the standard coach. A separate RAC coach has two
-- allocatable places per physical berth. Both use the same segment claim key.
ALTER TABLE seats ADD COLUMN rac_berth integer, ADD COLUMN rac_half smallint,
    ADD CHECK ((rac_berth IS NULL AND rac_half IS NULL) OR
               (rac_berth IS NOT NULL AND rac_half IS NOT NULL AND rac_berth>0 AND rac_half IN (1,2))),
    ADD UNIQUE(run_id,rac_berth,rac_half);
ALTER TABLE bookings ADD COLUMN shared_berth boolean NOT NULL DEFAULT false;
ALTER TABLE waitlist_entries ADD COLUMN accept_rac boolean NOT NULL DEFAULT false;
CREATE INDEX waitlist_offered ON waitlist_entries(booking_id) WHERE state='OFFERED';
CREATE VIEW active_waiters AS
    SELECT w.* FROM waitlist_entries w LEFT JOIN bookings b ON b.id=w.booking_id
    WHERE w.state='WAITING' OR (w.state='OFFERED' AND b.shared_berth AND b.state IN ('HELD','CONFIRMED'));

-- Catalog identities are immutable once created. Operators can add inventory.
CREATE FUNCTION stable_seat_layout() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF ROW(OLD.run_id,OLD.seat_no,OLD.rac_berth,OLD.rac_half)
       IS DISTINCT FROM ROW(NEW.run_id,NEW.seat_no,NEW.rac_berth,NEW.rac_half) THEN
       RAISE EXCEPTION 'seat identity and berth layout are immutable';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER stable_seat_layout BEFORE UPDATE ON seats FOR EACH ROW EXECUTE FUNCTION stable_seat_layout();
