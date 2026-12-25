-- The final passenger list. Preparing it releases unsold Tatkal berths. The waiting
-- list then gets a last few minutes of offers before it closes for good.
CREATE TABLE charts (
    run_id uuid PRIMARY KEY REFERENCES train_runs,
    prepared_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    closes_at timestamptz NOT NULL,
    closed_at timestamptz,
    CHECK (closes_at>=prepared_at)
);
CREATE INDEX charts_open ON charts(closes_at) WHERE closed_at IS NULL;
-- Tells a request that ran out of time from one its passenger withdrew.
ALTER TABLE waitlist_entries ADD COLUMN unconfirmed_at timestamptz;
CREATE INDEX waitlist_unconfirmed ON waitlist_entries(owner_id,unconfirmed_at) WHERE unconfirmed_at IS NOT NULL;
