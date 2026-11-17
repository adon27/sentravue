-- A camera can be placed in a group (block, hostel, floor...) of its own,
-- independent of its recorder: one NVR often carries cameras from several
-- buildings. NULL means "not placed"; the camera then shows under its
-- recorder's group. Deleting a group unplaces its cameras.
ALTER TABLE channels ADD COLUMN group_id INTEGER REFERENCES device_groups(id) ON DELETE SET NULL;
CREATE INDEX idx_channels_group ON channels(group_id);
