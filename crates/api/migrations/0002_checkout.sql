CREATE TABLE api_sessions (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    owner_id uuid NOT NULL,
    expires_at timestamptz NOT NULL
);

-- One logical payment per booking. Its UUID is also the provider idempotency key.
CREATE TABLE payments (
    booking_id uuid PRIMARY KEY REFERENCES bookings(id),
    attempt_id uuid NOT NULL UNIQUE,
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    state text NOT NULL CHECK (state IN ('PENDING','PAID','FAILED','REFUND_PENDING','REFUNDED')),
    retry_after timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX payments_work ON payments(created_at) WHERE state IN ('PENDING','REFUND_PENDING');

-- The simulated provider commits independently from the reservation transaction.
CREATE TABLE mock_charges (
    attempt_id uuid PRIMARY KEY,
    amount_minor bigint NOT NULL,
    outcome text NOT NULL CHECK (outcome IN ('CAPTURED','DECLINED','REFUNDED'))
);
CREATE TABLE payment_inbox (
    event_id uuid PRIMARY KEY,
    attempt_id uuid NOT NULL REFERENCES payments(attempt_id),
    received_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    processed_at timestamptz
);
CREATE INDEX payment_inbox_work ON payment_inbox(received_at) WHERE processed_at IS NULL;
