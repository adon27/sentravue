-- BE-08: retention and the free-space reserve select a location's
-- recordings ordered by start time (recording/mod.rs storage_pass); without
-- this index each pass scans the whole recordings table.
CREATE INDEX IF NOT EXISTS idx_recordings_location_time ON recordings(location_id, started_at);
