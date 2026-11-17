-- Finding the open condition of a device or camera (offline, video loss,
-- stream error...) runs on every lasting and every ending event. With only
-- single-column indexes it scanned a device's whole history (90 days kept),
-- so it slowed as the table grew.
CREATE INDEX idx_events_condition ON events(device_id, channel_id, kind);
