CREATE TABLE run_stops (
    run_id uuid NOT NULL REFERENCES train_runs(id),
    stop_index integer NOT NULL CHECK (stop_index>=0),
    station_code text NOT NULL CHECK (station_code ~ '^[A-Z0-9]{2,8}$'),
    PRIMARY KEY(run_id,stop_index)
);
CREATE INDEX stops_station ON run_stops(station_code,run_id,stop_index);
CREATE INDEX runs_date ON train_runs(origin_date,id);
CREATE FUNCTION validate_run_stop() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE stops integer;
BEGIN
    SELECT stop_count INTO STRICT stops FROM train_runs WHERE id=NEW.run_id FOR SHARE;
    IF NEW.stop_index>=stops THEN RAISE EXCEPTION 'station index outside route'; END IF;
    IF TG_OP='UPDATE' AND ROW(OLD.run_id,OLD.stop_index,OLD.station_code)
       IS DISTINCT FROM ROW(NEW.run_id,NEW.stop_index,NEW.station_code)
       THEN RAISE EXCEPTION 'published station identities are immutable'; END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER valid_stop BEFORE INSERT OR UPDATE ON run_stops FOR EACH ROW EXECUTE FUNCTION validate_run_stop();
CREATE FUNCTION freeze_catalog_identity() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' THEN RAISE EXCEPTION 'published station identities are immutable'; END IF;
    IF ROW(OLD.id,OLD.service_code,OLD.origin_date,OLD.stop_count)
       IS DISTINCT FROM ROW(NEW.id,NEW.service_code,NEW.origin_date,NEW.stop_count)
       THEN RAISE EXCEPTION 'create a new run for a revised timetable'; END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER stable_run BEFORE UPDATE ON train_runs FOR EACH ROW EXECUTE FUNCTION freeze_catalog_identity();
CREATE TRIGGER stable_station BEFORE DELETE ON run_stops FOR EACH ROW EXECUTE FUNCTION freeze_catalog_identity();
