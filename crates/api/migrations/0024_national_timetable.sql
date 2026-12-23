-- The timetable describes trains that repeat. A dated train, with its coaches and
-- berths, is created when someone first books it, because every train on every open
-- date would need hundreds of millions of rows.
ALTER TABLE stations DROP CONSTRAINT stations_code_check, ADD CHECK (code ~ '^[A-Z0-9]{1,8}$'),
    ADD COLUMN state text, ADD COLUMN latitude real, ADD COLUMN longitude real;
ALTER TABLE run_stops DROP CONSTRAINT run_stops_station_code_check,
    ADD CHECK (station_code ~ '^[A-Z0-9]{1,8}$');

CREATE TABLE services (
    number text PRIMARY KEY CHECK (number ~ '^[0-9]{5}$'),
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
    kind text NOT NULL,
    -- Days the train leaves its first station. Bit 0 is Monday.
    days integer NOT NULL CHECK (days BETWEEN 1 AND 127),
    -- Classes sold with a reservation. Empty means tickets are sold only at stations.
    classes text[] NOT NULL,
    -- The source listed no believable classes, so these are usual for this kind of train.
    classes_assumed boolean NOT NULL
);
CREATE TABLE service_stops (
    number text NOT NULL REFERENCES services ON DELETE CASCADE,
    stop_index integer NOT NULL CHECK (stop_index>=0),
    station_code text NOT NULL REFERENCES stations,
    -- Minutes after midnight in India on the day the train starts.
    arrives integer NOT NULL,
    departs integer NOT NULL CHECK (departs>=arrives),
    distance_km integer NOT NULL CHECK (distance_km>=0),
    PRIMARY KEY (number,stop_index)
);
CREATE INDEX service_stops_station ON service_stops(station_code,number,stop_index);

-- Usual coaches for each class. Seat 103041 is class 1, coach 3, berth 41: S3-41.
CREATE TABLE coach_plans (
    travel_class text PRIMARY KEY, position integer NOT NULL UNIQUE,
    coaches integer NOT NULL, berths integer NOT NULL
);
INSERT INTO coach_plans VALUES ('SL',1,8,72),('3A',2,4,72),('3E',3,2,80),('2A',4,2,52),
    ('1A',5,1,24),('CC',6,8,78),('EC',7,2,56),('2S',8,6,108),('FC',9,1,26);

CREATE FUNCTION india_time(day date, minutes integer) RETURNS timestamptz LANGUAGE sql STABLE AS $$
    SELECT (day + make_interval(mins => minutes)) AT TIME ZONE 'Asia/Kolkata'
$$;
-- The ID names its train and date, so search can return it before the run exists.
CREATE FUNCTION service_run(number text, day date) RETURNS uuid LANGUAGE sql STABLE AS $$
    SELECT (number || '000-' || to_char(day,'YYYY') || '-8000-8000-00000000' || to_char(day,'MMDD'))::uuid
$$;
-- The train and date behind an ID, when that train runs and its sales are open.
-- Booking opens 60 days ahead, as on Indian Railways.
CREATE FUNCTION open_service(run uuid) RETURNS TABLE(number text, day date) LANGUAGE sql STABLE AS $$
    SELECT s.number, d.day FROM services s
    JOIN generate_series(0,65) i ON true
    CROSS JOIN LATERAL (SELECT (statement_timestamp() AT TIME ZONE 'Asia/Kolkata')::date - 5 + i AS day) d
    WHERE s.number=left(run::text,5) AND service_run(s.number,d.day)=run
      AND (s.days >> (extract(isodow FROM d.day)::integer-1)) & 1 = 1 AND cardinality(s.classes)>0
$$;
CREATE FUNCTION tatkal_opening(day date, class text) RETURNS timestamptz LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN class<>'1A' THEN
        india_time(day-1, CASE WHEN class IN ('SL','2S','FC') THEN 660 ELSE 600 END) END
$$;
-- One berth in ten is sold as Tatkal.
CREATE FUNCTION planned_seats(class text) RETURNS TABLE(seat_no integer, tatkal boolean) LANGUAGE sql STABLE AS $$
    SELECT p.position*100000+c*1000+b, class<>'1A' AND ((c-1)*p.berths+b) > p.coaches*p.berths*9/10
    FROM coach_plans p, generate_series(1,p.coaches) c, generate_series(1,p.berths) b
    WHERE p.travel_class=class
$$;

CREATE FUNCTION ensure_run(run uuid) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE chosen record; stops integer; created integer;
BEGIN
    IF EXISTS (SELECT 1 FROM train_runs WHERE id=run) THEN RETURN true; END IF;
    SELECT * INTO chosen FROM open_service(run);
    IF NOT FOUND THEN RETURN false; END IF;
    SELECT count(*) INTO stops FROM service_stops p WHERE p.number=chosen.number;
    -- A concurrent booking waits here, then uses the run the first one created.
    INSERT INTO train_runs(id,service_code,origin_date,stop_count,service_name)
        SELECT run,s.number,chosen.day,stops,s.name FROM services s WHERE s.number=chosen.number
        ON CONFLICT DO NOTHING;
    GET DIAGNOSTICS created = ROW_COUNT;
    IF created=0 THEN RETURN true; END IF;
    INSERT INTO run_stops(run_id,stop_index,station_code,departure_at,distance_km)
        SELECT run,p.stop_index,p.station_code,
               india_time(chosen.day,CASE WHEN p.stop_index=stops-1 THEN p.arrives ELSE p.departs END),p.distance_km
        FROM service_stops p WHERE p.number=chosen.number ORDER BY p.stop_index;
    INSERT INTO seats(run_id,seat_no,travel_class,tatkal_reserved)
        SELECT run,p.seat_no,c,p.tatkal FROM services s, unnest(s.classes) c, planned_seats(c) p
        WHERE s.number=chosen.number;
    INSERT INTO tatkal_pools(run_id,travel_class,from_stop,to_stop,opens_at)
        SELECT run,c,0,stops-1,tatkal_opening(chosen.day,c) FROM services s, unnest(s.classes) c
        WHERE s.number=chosen.number AND c<>'1A';
    RETURN true;
END $$;

CREATE FUNCTION distance_fare(km integer, class text, quota text) RETURNS bigint LANGUAGE sql STABLE AS $$
    SELECT greatest(500, ceil((f.base_minor + f.per_km_minor::bigint*km)
             * (100 + CASE WHEN quota='TATKAL' THEN f.tatkal_percent ELSE 0 END) / 100.0 / 500)*500)::bigint
    FROM class_fares f WHERE f.travel_class=class AND km>0
$$;
CREATE OR REPLACE FUNCTION journey_fare(run uuid, boarding integer, alighting integer, class text, quota text)
RETURNS bigint LANGUAGE sql STABLE AS $$
    SELECT coalesce((
        SELECT distance_fare(z.distance_km-a.distance_km,class,quota)
        FROM run_stops a JOIN run_stops z ON z.run_id=a.run_id AND z.stop_index=alighting
        WHERE a.run_id=run AND a.stop_index=boarding),
        CASE WHEN NOT EXISTS (SELECT 1 FROM run_stops s WHERE s.run_id=run AND s.distance_km IS NOT NULL)
            THEN 10000 END)
$$;
