-- PTZ detection, second rule (19 Nov 2026). The first rule (0009) marked a
-- Dahua channel PTZ when the recorder reported pan/tilt, which every channel
-- behind a Dahua NVR does; on site it marked 110 fixed cameras. The new rule
-- also needs a movement range. This clears the marks that detection set on
-- the Dahua route (no ONVIF profile), keeps every mark an admin set by hand
-- (ptz_manual), and lets the one-time background check run again on every
-- Dahua device.
UPDATE channels
SET ptz_capable = 0
WHERE ptz_capable = 1
  AND ptz_manual IS NULL
  AND onvif_main_token = ''
  AND device_id IN (SELECT id FROM devices WHERE driver = 'dahua');

UPDATE devices SET ptz_checked_at = NULL WHERE driver = 'dahua';
