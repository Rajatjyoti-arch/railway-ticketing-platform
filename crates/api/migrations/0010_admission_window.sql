ALTER TABLE queue_entries ADD COLUMN issued_window bigint;
CREATE INDEX queue_issued_window ON queue_entries(issued_window,run_id) WHERE issued_window IS NOT NULL;
