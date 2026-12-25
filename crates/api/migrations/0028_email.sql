ALTER TABLE accounts ADD COLUMN email_verified_at timestamptz;

-- Written in the same transaction as the change it reports, then sent by a worker.
-- Text and links are made when it is sent, so no usable link is ever stored.
CREATE TABLE emails (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    owner_id uuid NOT NULL REFERENCES accounts,
    kind text NOT NULL CHECK (kind IN ('confirm','reset','ticket','upgraded','cancelled','offer','unconfirmed')),
    booking_id uuid REFERENCES bookings,
    waitlist_id uuid REFERENCES waitlist_entries,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    attempts smallint NOT NULL DEFAULT 0,
    retry_after timestamptz NOT NULL DEFAULT clock_timestamp(),
    sent_at timestamptz,
    CHECK ((kind IN ('confirm','reset'))=(booking_id IS NULL AND waitlist_id IS NULL)),
    CHECK ((kind='unconfirmed')=(waitlist_id IS NOT NULL)),
    UNIQUE (booking_id,kind),
    UNIQUE (waitlist_id,kind)
);
CREATE INDEX emails_due ON emails(retry_after) WHERE sent_at IS NULL;
CREATE INDEX emails_by_owner ON emails(owner_id,kind,created_at DESC);

CREATE TABLE email_links (
    token_digest bytea PRIMARY KEY CHECK (octet_length(token_digest)=32),
    owner_id uuid NOT NULL REFERENCES accounts,
    purpose text NOT NULL CHECK (purpose IN ('confirm','reset')),
    -- A link proves only the address it was sent to.
    email text NOT NULL,
    expires_at timestamptz NOT NULL
);
CREATE INDEX email_links_owner ON email_links(owner_id);
