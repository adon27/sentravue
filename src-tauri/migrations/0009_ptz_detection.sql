-- PTZ marks. A recorder's own PTZ check (Dahua) records when it last ran to
-- completion, so a sync that did not check never erases the stored mark. The
-- user can also mark a channel by hand; NULL means "leave it to detection",
-- 0 or 1 overrides what detection and imports find.
ALTER TABLE devices ADD COLUMN ptz_checked_at TEXT;
ALTER TABLE channels ADD COLUMN ptz_manual INTEGER;
