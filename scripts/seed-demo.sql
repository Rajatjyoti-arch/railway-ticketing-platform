-- Apply only to a local development database after the API has run migrations.
-- Inserts fixtures without resetting bookings or existing data.
BEGIN;
INSERT INTO train_runs (id, service_code, origin_date, stop_count)
VALUES ('00000000-0000-4000-8000-000000000001', 'DEMO-001', '2030-01-01', 4)
ON CONFLICT DO NOTHING;
INSERT INTO seats (run_id, seat_no)
SELECT '00000000-0000-4000-8000-000000000001'::uuid, generate_series(1, 20)
ON CONFLICT DO NOTHING;
-- Two additional logical places share berth 1 of the dedicated RAC coach.
INSERT INTO seats (run_id,seat_no,rac_berth,rac_half) VALUES
    ('00000000-0000-4000-8000-000000000001',101,1,1),
    ('00000000-0000-4000-8000-000000000001',102,1,2)
ON CONFLICT DO NOTHING;
INSERT INTO run_stops(run_id,stop_index,station_code)
SELECT '00000000-0000-4000-8000-000000000001'::uuid,stop,code
FROM (VALUES (0,'NDLS'),(1,'CNB'),(2,'PRYJ'),(3,'HWH')) AS route(stop,code)
ON CONFLICT DO NOTHING;
COMMIT;
