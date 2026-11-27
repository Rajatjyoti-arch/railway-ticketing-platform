-- A run is a service on its origin departure date, even overnight.
CREATE TABLE train_runs (
    id uuid PRIMARY KEY,
    service_code text NOT NULL,
    origin_date date NOT NULL,
    stop_count integer NOT NULL CHECK (stop_count BETWEEN 2 AND 1000),
    UNIQUE (service_code, origin_date)
);
CREATE TABLE seats (
    run_id uuid NOT NULL REFERENCES train_runs(id),
    seat_no integer NOT NULL CHECK (seat_no > 0),
    PRIMARY KEY (run_id, seat_no)
);
CREATE TABLE bookings (
    id uuid PRIMARY KEY,
    owner_id uuid NOT NULL,
    idempotency_key text NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 128),
    request jsonb NOT NULL,
    run_id uuid NOT NULL REFERENCES train_runs(id),
    from_stop integer NOT NULL CHECK (from_stop >= 0),
    to_stop integer NOT NULL CHECK (to_stop > from_stop),
    passengers integer NOT NULL CHECK (passengers BETWEEN 1 AND 6),
    state text NOT NULL CHECK (state IN ('HELD', 'CONFIRMED', 'EXPIRED', 'CANCELLED')),
    version bigint NOT NULL DEFAULT 1,
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (owner_id, idempotency_key),
    UNIQUE (id, run_id)
);
CREATE INDEX bookings_due ON bookings(expires_at, id) WHERE state = 'HELD';
-- Allocation history survives release of the live resource claims.
CREATE TABLE booking_seats (
    booking_id uuid NOT NULL,
    run_id uuid NOT NULL,
    seat_no integer NOT NULL,
    PRIMARY KEY (booking_id, run_id, seat_no),
    FOREIGN KEY (booking_id, run_id) REFERENCES bookings(id, run_id),
    FOREIGN KEY (run_id, seat_no) REFERENCES seats(run_id, seat_no)
);
CREATE TABLE seat_segment_claims (
    run_id uuid NOT NULL,
    seat_no integer NOT NULL,
    segment integer NOT NULL CHECK (segment >= 0),
    booking_id uuid NOT NULL,
    PRIMARY KEY (run_id, seat_no, segment),
    FOREIGN KEY (booking_id, run_id, seat_no)
        REFERENCES booking_seats(booking_id, run_id, seat_no)
);
CREATE INDEX claims_booking ON seat_segment_claims(booking_id);
CREATE TABLE outbox_events (
    event_id uuid PRIMARY KEY,
    booking_id uuid NOT NULL REFERENCES bookings(id),
    aggregate_version bigint NOT NULL,
    event_type text NOT NULL,
    payload jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    published_at timestamptz,
    UNIQUE (booking_id, aggregate_version)
);
CREATE INDEX outbox_pending ON outbox_events(created_at, event_id) WHERE published_at IS NULL;
