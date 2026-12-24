-- Waitlist priority runs on every hold and availability read. The older partial
-- indexes cover only WAITING rows, so shared-berth offers forced a full scan.
CREATE INDEX waitlist_priority ON waitlist_entries(run_id, travel_class, quota, ticket)
    WHERE state IN ('WAITING','OFFERED');
DROP INDEX waitlist_pool;
