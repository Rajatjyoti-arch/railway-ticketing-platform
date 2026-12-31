-- A search reads every stop at both stations. With the times and distance in the index, it no longer
-- fetches hundreds of rows spread over the table, which took seconds on a database that had just started.
CREATE INDEX service_stops_search ON service_stops(station_code,number,stop_index) INCLUDE (arrives,departs,distance_km);
CREATE INDEX run_stops_search ON run_stops(station_code,run_id,stop_index) INCLUDE (departure_at,arrival_at,distance_km);
DROP INDEX service_stops_station;
DROP INDEX stops_station;
