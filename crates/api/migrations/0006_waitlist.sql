CREATE TABLE waitlist_entries (
    id uuid PRIMARY KEY,
    ticket bigint GENERATED ALWAYS AS IDENTITY,
    owner_id uuid NOT NULL,
    run_id uuid NOT NULL REFERENCES train_runs(id),
    from_stop integer NOT NULL CHECK (from_stop>=0),
    to_stop integer NOT NULL CHECK (to_stop>from_stop),
    passengers integer NOT NULL CHECK (passengers BETWEEN 1 AND 6),
    idempotency_key text NOT NULL,
    state text NOT NULL DEFAULT 'WAITING' CHECK(state IN ('WAITING','OFFERED','CANCELLED')),
    booking_id uuid REFERENCES bookings(id),
    CHECK ((state='OFFERED')=(booking_id IS NOT NULL)),
    UNIQUE(owner_id,idempotency_key)
);
CREATE INDEX waitlist_head ON waitlist_entries(run_id,ticket) WHERE state='WAITING';
