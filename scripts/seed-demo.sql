-- Apply only to a local development database after the API has run migrations.
-- Inserts fixtures without resetting bookings or existing data.
BEGIN;
INSERT INTO train_runs (id, service_code, origin_date, stop_count)
VALUES ('00000000-0000-4000-8000-000000000001', 'DEMO-001', '2030-01-01', 4)
ON CONFLICT DO NOTHING;
INSERT INTO seats (run_id, seat_no)
SELECT '00000000-0000-4000-8000-000000000001'::uuid, generate_series(1, 20)
ON CONFLICT DO NOTHING;
COMMIT;
