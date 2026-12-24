-- Trains wait at stations along the way, so passengers leaving there need the arrival
-- time. Trains published by hand give one time per station and leave this empty.
ALTER TABLE run_stops ADD COLUMN arrival_at timestamptz;
UPDATE run_stops s SET arrival_at=india_time(r.origin_date,p.arrives)
FROM train_runs r JOIN service_stops p ON p.number=r.service_code
WHERE s.run_id=r.id AND s.stop_index=p.stop_index AND s.station_code=p.station_code
  -- Compare as text. Trains published by hand may have codes that fit no such ID.
  AND r.id::text=r.service_code || to_char(r.origin_date,'"000-"YYYY"-8000-8000-00000000"MMDD');

CREATE OR REPLACE FUNCTION ensure_run(run uuid) RETURNS boolean LANGUAGE plpgsql AS $$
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
    INSERT INTO run_stops(run_id,stop_index,station_code,arrival_at,departure_at,distance_km)
        SELECT run,p.stop_index,p.station_code,india_time(chosen.day,p.arrives),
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
