-- Count failures per email and client network, so a stranger who knows an address
-- cannot keep its owner out. Emails are stored only as digests.
CREATE TABLE sign_in_failures (
    email_digest bytea NOT NULL CHECK (octet_length(email_digest)=32),
    network inet NOT NULL,
    failures integer NOT NULL DEFAULT 1,
    last_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (email_digest, network)
);
CREATE INDEX sign_in_failures_age ON sign_in_failures(last_at);
-- Replaced before any release used them.
ALTER TABLE accounts DROP COLUMN failed_logins, DROP COLUMN locked_until;

-- A route with some distances but not both of these has no known price. Only runs
-- without any distances keep the flat simulation price.
CREATE OR REPLACE FUNCTION journey_fare(run uuid, boarding integer, alighting integer, class text, quota text)
RETURNS bigint LANGUAGE sql STABLE AS $$
    SELECT coalesce((
        SELECT greatest(500, ceil((f.base_minor + f.per_km_minor::bigint*(z.distance_km-a.distance_km))
                 * (100 + CASE WHEN quota='TATKAL' THEN f.tatkal_percent ELSE 0 END) / 100.0 / 500)*500)::bigint
        FROM run_stops a JOIN run_stops z ON z.run_id=a.run_id AND z.stop_index=alighting
        JOIN class_fares f ON f.travel_class=class
        WHERE a.run_id=run AND a.stop_index=boarding AND z.distance_km>a.distance_km),
        CASE WHEN NOT EXISTS (SELECT 1 FROM run_stops s WHERE s.run_id=run AND s.distance_km IS NOT NULL)
            THEN 10000 END)
$$;
