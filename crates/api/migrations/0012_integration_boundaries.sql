-- Existing attempts used the local ledger exclusively.
ALTER TABLE payments ADD COLUMN charge_started_at timestamptz;
UPDATE payments p SET charge_started_at=p.created_at
WHERE EXISTS (SELECT 1 FROM mock_charges m WHERE m.attempt_id=p.attempt_id);

CREATE TABLE external_identities (
    issuer text NOT NULL CHECK (octet_length(issuer) BETWEEN 1 AND 2048),
    subject text NOT NULL CHECK (octet_length(subject) BETWEEN 1 AND 255),
    owner_id uuid NOT NULL UNIQUE,
    PRIMARY KEY (issuer, subject)
);
