-- Limit the index scan to the logged-in passenger's latest journeys.
CREATE INDEX bookings_by_owner ON bookings(owner_id, created_at DESC, id DESC);
CREATE INDEX waitlist_by_owner ON waitlist_entries(owner_id, ticket DESC) WHERE state='WAITING';
