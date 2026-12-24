-- Synthetic services on a familiar corridor. Only populate newly inserted runs.
-- Use the origin calendar date in India even when a train crosses midnight.
DO $fixtures$
DECLARE
    day date;
    trip uuid;
    line integer;
    reverse_route boolean;
    first_stop timestamptz;
    duration integer;
    service text;
    stations text[];
    sector record;
BEGIN
    INSERT INTO stations VALUES ('NDLS','New Delhi'),('CNB','Kanpur Central'),
        ('PRYJ','Prayagraj Junction'),('HWH','Howrah Junction') ON CONFLICT DO NOTHING;
    FOR day IN SELECT (now() AT TIME ZONE 'Asia/Kolkata')::date + i FROM generate_series(1,7) i LOOP
        FOREACH reverse_route IN ARRAY ARRAY[false,true] LOOP
            stations := CASE WHEN reverse_route THEN ARRAY['HWH','PRYJ','CNB','NDLS']
                             ELSE ARRAY['NDLS','CNB','PRYJ','HWH'] END;
            FOR line IN 1..3 LOOP
                service := 'RP' || (12000 + 2*line - reverse_route::integer);
                INSERT INTO train_runs VALUES(gen_random_uuid(),service,day,4,
                        (ARRAY['Ganga Express','Eastern Mail','Sunset Rajdhani'])[line])
                    ON CONFLICT DO NOTHING RETURNING id INTO trip;
                CONTINUE WHEN trip IS NULL;
                first_stop := (day + (ARRAY[time '06:15',time '11:40',time '18:05'])[line])
                              AT TIME ZONE 'Asia/Kolkata';
                duration := (ARRAY[960,1050,915])[line];
                INSERT INTO run_stops(run_id,stop_index,station_code,departure_at,distance_km)
                    SELECT trip,i-1,stations[i],first_stop + make_interval(mins => duration *
                        (CASE WHEN reverse_route THEN (ARRAY[0,56,70,100])[i]
                         ELSE (ARRAY[0,30,44,100])[i] END)/100),
                        (CASE WHEN reverse_route THEN ARRAY[0,814,1007,1447] ELSE ARRAY[0,440,633,1447] END)[i]
                    FROM generate_series(1,4) i;
                FOR sector IN SELECT * FROM (VALUES('SL',0,11),('3A',100,10),('2A',200,10)) t(code,base,hour) LOOP
                    INSERT INTO seats(run_id,seat_no,travel_class,tatkal_reserved)
                        SELECT trip,sector.base+i,sector.code,i<=4
                        FROM generate_series(1,(ARRAY[28,16,10])[line]) i;
                    INSERT INTO tatkal_pools(run_id,travel_class,from_stop,to_stop,opens_at)
                        VALUES (trip,sector.code,0,3,((day-1)+make_time(sector.hour,0,0)) AT TIME ZONE 'Asia/Kolkata');
                END LOOP;
                IF line=3 THEN
                    INSERT INTO sales(run_id,signing_key,grants_per_second,capacity)
                        VALUES(trip,uuid_send(gen_random_uuid()) || uuid_send(gen_random_uuid()),2,1000);
                END IF;
            END LOOP;
        END LOOP;
    END LOOP;
END $fixtures$;
