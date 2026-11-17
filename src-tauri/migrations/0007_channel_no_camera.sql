-- A recorder keeps a title for every channel slot, including slots with no
-- camera behind them (never connected, or the camera moved to another
-- recorder). The recorder's own camera state (Dahua LogicDeviceManager
-- getCameraState: "Empty") marks such a slot here. The channel is kept,
-- with its name and enabled state; Live View does not dial it, and the flag
-- clears by itself once the recorder reports a camera again.
ALTER TABLE channels ADD COLUMN no_camera INTEGER NOT NULL DEFAULT 0;
