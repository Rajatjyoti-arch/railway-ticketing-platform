-- Everything here is additive, so the previous release keeps working.
ALTER TABLE train_runs ADD COLUMN service_name text CHECK (length(service_name) BETWEEN 1 AND 80);
ALTER TABLE run_stops ADD COLUMN distance_km integer CHECK (distance_km BETWEEN 0 AND 20000);
CREATE TABLE stations (
    code text PRIMARY KEY CHECK (code ~ '^[A-Z0-9]{2,8}$'),
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 80)
);

-- SAMPLE prices. An operator must replace them before selling real tickets.
CREATE TABLE class_fares (
    travel_class text PRIMARY KEY CHECK (travel_class IN ('SL','2S','FC','3E','3A','2A','CC','EC','1A')),
    base_minor integer NOT NULL CHECK (base_minor BETWEEN 0 AND 10000000),
    per_km_minor integer NOT NULL CHECK (per_km_minor BETWEEN 0 AND 100000),
    tatkal_percent integer NOT NULL DEFAULT 30 CHECK (tatkal_percent BETWEEN 0 AND 200)
);
INSERT INTO class_fares(travel_class,base_minor,per_km_minor,tatkal_percent) VALUES
    ('2S',3000,30,10),('SL',5000,45,30),('CC',9000,95,30),('3E',9000,105,30),('3A',10000,120,30),
    ('FC',12000,150,30),('2A',14000,170,30),('EC',16000,210,30),('1A',20000,290,0);

-- Price per passenger, rounded up to five rupees. Runs without distances keep
-- the original flat simulation price.
CREATE FUNCTION journey_fare(run uuid, boarding integer, alighting integer, class text, quota text)
RETURNS bigint LANGUAGE sql STABLE AS $$
    SELECT coalesce((
        SELECT greatest(500, ceil((f.base_minor + f.per_km_minor::bigint*(z.distance_km-a.distance_km))
                 * (100 + CASE WHEN quota='TATKAL' THEN f.tatkal_percent ELSE 0 END) / 100.0 / 500)*500)::bigint
        FROM run_stops a JOIN run_stops z ON z.run_id=a.run_id AND z.stop_index=alighting
        JOIN class_fares f ON f.travel_class=class
        WHERE a.run_id=run AND a.stop_index=boarding AND z.distance_km>a.distance_km), 10000)
$$;

-- The group price is fixed when seats are held. Later price changes never alter it.
ALTER TABLE bookings ADD COLUMN fare_minor bigint CHECK (fare_minor > 0),
    ADD COLUMN pnr text UNIQUE CHECK (pnr ~ '^[1-9][0-9]{9}$');
CREATE FUNCTION assign_pnr() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    LOOP
        NEW.pnr := (1000000000 + floor(random()*9000000000))::bigint::text;
        EXIT WHEN NOT EXISTS (SELECT 1 FROM bookings WHERE pnr=NEW.pnr);
    END LOOP;
    RETURN NEW;
END $$;
-- A simultaneous duplicate still fails the unique key, and settlement retries.
CREATE TRIGGER booking_pnr BEFORE UPDATE OF state ON bookings
FOR EACH ROW WHEN (NEW.state='CONFIRMED' AND NEW.pnr IS NULL) EXECUTE FUNCTION assign_pnr();

CREATE TABLE booking_passengers (
    booking_id uuid NOT NULL REFERENCES bookings(id),
    position smallint NOT NULL CHECK (position BETWEEN 1 AND 6),
    full_name text NOT NULL CHECK (length(full_name) BETWEEN 2 AND 80),
    age smallint NOT NULL CHECK (age BETWEEN 0 AND 120),
    PRIMARY KEY (booking_id, position)
);

CREATE TABLE accounts (
    owner_id uuid PRIMARY KEY,
    email text NOT NULL UNIQUE CHECK (email=lower(email) AND length(email) BETWEEN 3 AND 254),
    display_name text NOT NULL CHECK (length(display_name) BETWEEN 2 AND 80),
    password_hash text NOT NULL,
    is_admin boolean NOT NULL DEFAULT false,
    failed_logins integer NOT NULL DEFAULT 0,
    locked_until timestamptz,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE admin_actions (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    owner_id uuid NOT NULL,
    action text NOT NULL,
    detail jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

-- Cleanup scans only rows that are old enough to remove.
CREATE INDEX sessions_expiry ON api_sessions(expires_at);
CREATE INDEX outbox_published ON outbox_events(published_at) WHERE published_at IS NOT NULL;
CREATE INDEX payment_inbox_processed ON payment_inbox(processed_at) WHERE processed_at IS NOT NULL;
