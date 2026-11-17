-- Device clock as last read by a driver probe. Recorder clocks drift (one
-- Hikvision DVR on site ran 3 h 47 min slow), and footage searched by time
-- is wrong by the same amount, so the skew is kept and shown.
ALTER TABLE devices ADD COLUMN clock_skew_secs INTEGER;
ALTER TABLE devices ADD COLUMN clock_checked_at TEXT;
