-- The token fences publishers that return after another process takes over.
ALTER TABLE outbox_events ADD COLUMN lease_token uuid,
    ADD COLUMN lease_until timestamptz;
CREATE INDEX outbox_booking_pending ON outbox_events(booking_id, aggregate_version)
    WHERE published_at IS NULL;
