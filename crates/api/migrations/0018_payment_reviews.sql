-- The sampler counts only unresolved reviews, including those in backoff.
-- The same index supports listing the oldest attempts during triage.
CREATE INDEX payments_open_reviews ON payments(created_at)
    WHERE state='REVIEW_REQUIRED';
