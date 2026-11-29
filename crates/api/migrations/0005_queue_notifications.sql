-- PostgreSQL delivers notifications only after a transaction commits. A notification
-- wakes readers; the persisted queue entry remains the source of the grant.
CREATE FUNCTION notify_admitted_owner() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('railway_queue_admitted_v1', NEW.run_id::text || '/' || NEW.owner_id::text);
    RETURN NEW;
END
$$;
CREATE TRIGGER queue_admitted AFTER UPDATE OF expires_at ON queue_entries
FOR EACH ROW WHEN (OLD.expires_at IS NULL AND NEW.expires_at IS NOT NULL)
EXECUTE FUNCTION notify_admitted_owner();
