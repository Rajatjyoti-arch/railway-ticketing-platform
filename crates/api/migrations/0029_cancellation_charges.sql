-- What a cancellation gives back. Empty means the whole amount.
ALTER TABLE payments ADD COLUMN refund_minor bigint CHECK (refund_minor BETWEEN 0 AND amount_minor);
ALTER TABLE mock_charges ADD COLUMN refunded_minor bigint;

-- The least kept for each passenger, in paise.
CREATE TABLE cancellation_fees (
    travel_class text PRIMARY KEY, flat_minor bigint NOT NULL CHECK (flat_minor>=0)
);
INSERT INTO cancellation_fees VALUES ('1A',24000),('EC',24000),('2A',20000),('FC',20000),
    ('3A',18000),('CC',18000),('3E',18000),('SL',12000),('2S',6000);
-- The share of the fare kept from this many hours before departure. Closer than the
-- last row, nothing is refunded.
CREATE TABLE cancellation_windows (
    hours_before integer PRIMARY KEY, percent integer NOT NULL CHECK (percent BETWEEN 0 AND 100)
);
INSERT INTO cancellation_windows VALUES (72,0),(24,25),(8,50);

-- What cancelling this paid booking would return now.
CREATE FUNCTION cancellation_refund(booking uuid) RETURNS bigint LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN b.quota='TATKAL' THEN 0
        -- A shared berth costs only a small charge until half an hour before departure.
        WHEN b.shared_berth THEN CASE WHEN t.remaining>=interval '30 minutes' THEN
            greatest(0,p.amount_minor-b.passengers*CASE WHEN b.travel_class='2S' THEN 3000 ELSE 6000 END) ELSE 0 END
        -- Checked by itself, because greatest() skips empty values.
        WHEN w.percent IS NULL THEN 0
        ELSE greatest(0,p.amount_minor-greatest(f.flat_minor*b.passengers,
            ceil(p.amount_minor*w.percent/100.0)::bigint)) END
    FROM bookings b JOIN payments p ON p.booking_id=b.id
    JOIN cancellation_fees f USING (travel_class)
    CROSS JOIN LATERAL (SELECT booking_cutoff(b.run_id,b.from_stop)-clock_timestamp() AS remaining) t
    LEFT JOIN LATERAL (SELECT percent FROM cancellation_windows
        WHERE t.remaining>=make_interval(hours => hours_before) ORDER BY hours_before DESC LIMIT 1) w ON true
    WHERE b.id=booking
$$;
