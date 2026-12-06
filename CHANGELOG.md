# Changelog

All notable changes to Sentravue are recorded here. Versions follow
[Semantic Versioning](https://semver.org). Pre-1.0 versions may change
behaviour and data formats between releases.

## [Unreleased]

## [1.4.0] - 2026-12-06

### Changed

- Version number moved from 0.1.4 to 1.4.0. No functional changes.

## [0.1.4] - 2026-12-05

### Added

- Password reset: the window that shows the temporary password has a
  **Copy password** button. It copies only the password and keeps it out of
  the Windows clipboard history.

## [0.1.3] - 2026-12-05

### Changed

- Sentravue now starts in full screen. F11 leaves and returns to full screen;
  Alt+F4 closes (it asks first). Leaving full screen in Live View or Playback
  keeps the window as it was.
- Home: removed the decorative circles from the welcome banner.

## [0.1.2] - 2026-12-02

### Added

- Forgotten passwords: **Forgot password?** on the sign-in screen. Operators
  are pointed to an administrator; any account, including the last
  administrator, can be reset by someone with Windows administrator rights on
  the computer (Windows asks for approval). Sentravue shows a temporary
  password once and asks for a new one at the next sign-in; the reset is
  audited. Also from an elevated terminal:
  `Sentravue.exe --reset-password <user name>`.

## [0.1.1] - 2026-12-01

### Fixed

- Playback: on 1366×768 screens the Exports and Full screen buttons were
  pushed off the right edge. The header now shortens the result count and
  shows Exports as an icon when space is short.
- Playback: the hour labels under the timeline overlapped on narrow screens
  ("00:0003:00"). The number of labels now follows the timeline's width, at
  least 72 px apart.
- Live View and Playback on 21:9 and 32:9 ultrawide screens: "Stretch to
  fill" pulled camera pictures far out of shape in wide tiles. Stretching now
  stops at 16:9 (or the camera's own shape, if wider); beyond that the picture
  is centred with dark bands. 16:9 screens and TVs are unchanged.
- Interface size "Automatic": ultrawide screens were enlarged as if they
  were 4K TVs (a 3440×1440 screen got 200% and only 720 px of height). The
  size now follows the screen's 16:9-equivalent width, and 8K and 5K screens
  left at 100% Windows scaling get 400% and 250%. New manual sizes: 250%,
  300% and 400%, for TVs watched from across a room.

## [0.1.0] - development preview

First development build. **Not a stable release**; several modules are
missing (see the README status table).

### Changed

- The project is renamed from **CUL VMS** to **Sentravue** and published as
  an open-source alternative to SmartPSS, KVMS Pro and iVMS-4200.
  Application identifier `io.github.adon27.sentravue`, data folder
  `%ProgramData%\Sentravue`, database `sentravue.db`, Windows group
  `Sentravue Operators`, environment variable `SENTRAVUE_DATA_DIR`.

### Upgrading from CUL VMS

- The installer uninstalls CUL VMS (keeping its data), renames
  `%ProgramData%\CUL VMS` to `%ProgramData%\Sentravue` and renames the group
  `CUL VMS Operators` to `Sentravue Operators`. The group keeps its SID, so
  existing members and folder permissions keep working.
- At first start Sentravue takes over any CUL VMS data the installer could
  not move, renames `culvms.db`, rewrites stored paths that pointed inside the
  old folder, keeps the automatic sign-in and removes the old start-up entry.
- Recorder passwords saved by CUL VMS are still decrypted; nothing has to be
  re-entered. The compatibility code is in `src-tauri/src/legacy.rs`.

### Added

- Rust core engine with SQLite storage and versioned migrations.
- Stream engine: RTSP/RTP (TCP, UDP optional) for H.264, H.265 and MJPEG;
  one connection per stream shared by all viewers; bounded fan-out with
  key-frame resynchronisation; exponential reconnect backoff with jitter;
  slow retry after rejected credentials; idle release; configurable limit
  on simultaneous viewers; measured per-stream statistics.
- Loopback media plane with single-use tickets; decoding through the
  platform codecs (WebCodecs) with hardware preference and fallback.
- Device management: ONVIF, generic RTSP, Hikvision and Dahua (RTSP address
  schemes + ONVIF); groups; connection test; channel discovery; bulk
  enable/disable/move/delete; inventory import/export without passwords.
- Discovery: ONVIF WS-Discovery; range scan restricted to authorised
  private networks.
- Live view: 1–64 tile presets and custom grids to 16×16; drag and drop;
  maximise; full screen; snapshots; saved, shared and favourite layouts;
  automatic main/sub stream selection; keyboard shortcuts.
- PTZ through ONVIF: continuous move, zoom, presets, preset tours.
- Events: device offline/online, video loss/restored, rejected
  credentials, stream errors; history, filters, acknowledgement, alerts.
- Security: first-run administrator setup, Argon2id, lockout, idle
  locking, role-based permissions with camera/group scope, DPAPI-protected
  camera credentials, hash-chained append-only audit log.
- Administration: settings, authorised networks, backup and staged
  restore, diagnostics, dashboard.
- Local recording: manual, continuous and weekly-scheduled recording of
  any camera to fragmented MP4 without re-encoding; files rotated at a
  configurable length; SHA-256 per file; integrity verification; recovery
  of files left open by a crash.
- Storage: multiple locations (local or network folders), free-space
  reserve with oldest-first deletion, age-based retention, storage
  warning/critical events.
- Playback of local recordings: 24-hour timeline per camera and day,
  seek, speed 0.25×–16×, frame stepping, snapshot, file export; playback
  streams from storage so files of any size play.
- Optional automatic sign-in on a computer, allowed by an administrator
  setting.
- Camera simulator (`tests/camsim`) and automated unit, backend
  end-to-end and UI end-to-end tests.
- Windows NSIS installer configuration; CI workflows (not yet run on GitHub).
- Start-up H.265 check: each graphics adapter is asked (Direct3D 11) for
  the HEVC decoder profiles, and Windows for an HEVC decoder component. A
  computer that cannot decode H.265 gets a clear warning event (many
  cameras send H.265 only); the result is in Diagnostics and available to
  the UI (`decoder_capability`).
- The installer contains Microsoft's WebView2 offline installer, so it
  installs without internet access (the installer grows from about 7 MB
  to about 213 MB).
- Unattended operation: Sentravue starts when a Windows user signs in
  (setting "Start Sentravue when Windows starts", on by default; the
  uninstaller removes the entry), and Windows restarts it after a crash,
  a hang or an update reboot (Application Restart). If the WebView2
  display process crashes or hangs, the window reloads; if the WebView2
  browser process is lost, Sentravue restarts. Each recovery is recorded
  as an event.
- Soak-test monitor (`scripts/soak/monitor.mjs`) and procedure
  (`docs/SOAK-TEST.md`) for multi-day runs on the real workstation.
- Single running copy: starting Sentravue again focuses the open window
  instead of opening a second copy that would double every camera stream.
- Orderly shutdown: on exit, open recordings are finalised, stream pulls
  stopped, the database write-ahead log merged into the main file, and
  the database closed. A shutdown line is written to the log.
- Recording health check: every 10 minutes (setting) each online Dahua
  and Hikvision recorder is asked what every enabled camera recorded in
  the last 15 minutes (setting) and how its disks are. A camera that is
  not recording, and a missing, failed, unformatted or full
  (not-overwriting) disk, raise an event when the problem starts and when
  it clears (`recording_missing`, `recording_restored`,
  `recorder_no_disk`, `recorder_disk_error`, `recorder_disk_full`,
  `recorder_disk_ok`). Latest results per recorder and camera through the
  `recording_health` command. At most 4 recorders at a time; offline
  recorders and recorders rejecting the password are not contacted. Not
  yet run against real recorders.
- Panics are written to the log file with their location and thread.
- Device and channel status changes are written to the log.
- Shared data per computer: the database, logs and backups live in
  `%ProgramData%\Sentravue` for every Windows account, with restricted
  folder permissions. Version 0.1 data is moved there on first start.
- Device passwords use DPAPI machine scope and are re-encrypted from user
  scope at start-up; the automatic sign-in secret stays per account.
- The installer asks whether to install for everyone or only the current
  user.
- Vendor drivers without SDKs: Dahua (HTTP CGI) and Hikvision (ISAPI),
  both with Digest authentication. They read the model, firmware, serial
  number, every channel with its own name (including cameras behind an
  NVR) and the device clock. ONVIF is used as a fallback.
- Adding a Dahua, Hikvision or ONVIF device now imports its channels by
  itself, in the background. Previously no channels were created until the
  device was probed or channels were generated by hand, so Live View kept
  showing "No cameras yet" after a device was added. The outcome is
  recorded as an event and, on failure, in the device's status detail.
- Device clock skew is stored per device, and an event is raised when a
  device clock is 30 s or more away from this computer's.
- Import from SmartPSS / KVMS Pro (Device Manager export, XML) and
  iVMS-4200 (device list, CSV). Passwords are entered at import (one for
  all, with per-address overrides), never read from the files. The local
  PC-NVR is skipped; devices already added are reported, not duplicated.
  Each imported device then reads its channels as on manual add.
- Dahua devices take their type (NVR, hybrid DVR, DVR, camera) from the
  device class they report.
- Cameras can be placed in a group of their own (block, hostel, floor),
  independent of their recorder (`channels.group_id`, `move_channels`).
  Access through group grants still follows the recorder's group.
- Device supervisor: every enabled device is checked on its own schedule.
  Dahua and Hikvision devices are checked with a real login, which also
  refreshes the clock reading, so "online" means the device accepts CUL
  VMS's credentials. Failing devices are retried with backoff (5 s up to
  5 min). The status gives a reason (no response, connection refused,
  credentials rejected). After rejected credentials no further logins are
  tried until the device settings change, so the camera account is not
  locked. A device without channels imports them when it comes online.
- Recorder alarms (`src-tauri/src/device_events/`): one long-lived alarm
  subscription per enabled Dahua (`eventManager.cgi?action=attach`) and
  Hikvision (`ISAPI/Event/notification/alertStream`) device. Motion, video
  loss, tampering, alarm inputs, disk full/error, illegal access, IP
  conflict, network down, recording failure, line crossing, intrusion and
  face events are recorded as events with their device and channel and
  reach the window as `vms://event`. Repeats within 10 s are one event;
  heartbeats are ignored. Dropped streams reconnect with backoff (5 s to
  5 min); no login is tried while a device's password is rejected, and a
  refused subscription waits for the device settings to change. New
  setting "Receive alarms from recorders" (on by default). **Not yet run
  against real recorders.**
- Device time sync: set the clock of selected or all Dahua and Hikvision
  devices to this computer's time (`sync_device_time`). Each device is
  read before and after, and only counts as synced when the read-back
  agrees within 3 s. Optional daily automatic sync at a chosen hour
  (setting "Daily device time sync", off by default). Devices can be
  switched to an NTP server (`enable_device_ntp`). All changes are
  audited. The device-side calls follow the vendors' published APIs and
  have not yet been run against real recorders.
- Device search finds Dahua and Hikvision devices. The address-range
  scan (which crosses routers) identifies each candidate with one
  request without credentials: Dahua by its login realm, which also gives
  the serial number, Hikvision by its ISAPI web server. The local search
  adds Hikvision SADP and Dahua's device search to ONVIF, merged by
  address. Results suggest the driver to use when adding.
- Playback from the recorders (Dahua NVR/XVR, Hikvision DVR), as in
  SmartPSS and iVMS: `search_device_recordings` lists a camera's
  recordings for up to 7 days (Dahua `mediaFileFind`, Hikvision ISAPI
  search), and `open_device_playback` plays from a chosen time over the
  same media connection as live video. Times are corrected for the
  recorder's clock skew both ways. A playback stops at the end of its
  range instead of reconnecting, resumes where it was after a network
  fault, and does not change the camera's live status. Opening a
  playback is audited. Seek reopens from the new time; speed control is
  not available yet.
- Clip export from the recorders (`export_device_clip`): up to 4 hours,
  written to MP4 without re-encoding, with a SHA-256 and a JSON report
  (camera, recorder, range, clock skew, user, time) beside the file.
  Background jobs with progress and cancel (a cancelled export leaves no
  partial file); at most 2 per recorder and 10 in all; audited at start
  and finish.
- Playback speed for recorder playback (1/4x to 8x) and faster-than-real-
  time export (2x to 8x), sent to the recorder as the RTSP `Scale`
  header. This needs a patched copy of retina 0.4.22 in
  `src-tauri/vendor/retina` (MIT OR Apache-2.0; change described in
  `SENTRAVUE-PATCH.md`). Normal speed sends no `Scale`, so live video and
  1x playback are unchanged. Recorders that ignore `Scale` play at
  normal speed.
- Database safety: a copy is saved in `backups` before each schema
  upgrade (`pre-migration-<from>-to-<to>-<time>.db`); a database or
  backup made by a newer Sentravue is refused with a clear message instead
  of failing silently; a daily automatic backup (setting
  `backup.daily_at`, default 02:00) keeps the newest 14 automatic
  backups (setting `backup.keep`); Diagnostics shows the last backup.
- Restore: the staged backup is checked again at start-up and set aside
  if unusable; the replaced database keeps its write-ahead log; if the
  restored database will not open the previous one is put back; the
  restore is recorded in the restored database's audit log; recording
  files the restored database does not list are reported (not deleted).
- Age retention now also expires recordings in disabled storage locations;
  free-space checks and alarms still skip them.
- Migration 0006 adds an index on recordings (location, start time), so a
  retention pass no longer scans the whole table.
- The recorder refuses to start new recordings once shutdown has begun.
- Live View: recorders whose cameras have not been read yet (unreachable
  since they were added, or a refused password) are listed under
  "By recorder" with the reason, as SmartPSS lists offline devices. When
  recorders exist but no cameras have been read, the grid says "Waiting for
  the recorders" instead of offering "Add a device". A recorder named after
  its IP shows the IP once.

### Security

- The shared data folder `%ProgramData%\Sentravue` is limited to the new
  local Windows group **Sentravue Operators** (plus Administrators and
  SYSTEM). The installer creates the group, adds the installing account,
  and applies the permissions on every install and upgrade, including when
  the folder already exists. Other Windows accounts can no longer read the
  recorder passwords or change Sentravue users. A Windows account outside
  the group sees a message telling the administrator what to run.
- A non-Administrator holding `users.manage` can grant only permissions
  and cameras it holds itself, and cannot assign, edit or remove the
  Administrator role or more powerful accounts.
- Restoring a backup requires the Administrator role. Its password
  re-entry counts towards the account lockout. Automatic sign-ins are
  cleared after a restore.
- A stored device password is only sent to that device's own address:
  testing or moving a device to another address needs the password again,
  and a camera whose stream address names another host is refused.
- RTSP authentication is Digest only (vendored retina built without Basic
  support), so a host impersonating a camera cannot obtain the password in
  plain text.

### Known issues and limitations

- Downgrading is not supported: once a newer build has upgraded the
  database, an older build refuses to start. Restore the matching
  `backups/pre-migration-*.db` if a downgrade is ever needed.

- No hardware validation of any kind (see docs/COMPATIBILITY.md).
- H.265 and MJPEG paths are untested. RTP over UDP is untested.
- Local recording and playback are tested with the camera simulator
  only. Event-triggered recording is not implemented.
- Not implemented: playback from NVRs/cameras (ONVIF Profile G), audio,
  camera-generated events (motion, alarms),
  multi-monitor video walls, manufacturer SDKs, RTSP over TLS, network
  interface selection, automatic updates, PTZ focus.
- Binaries and installer are unsigned.
- Long-duration stability and performance on real streams are unmeasured.

### Security

- No known vulnerabilities at the time of writing. Report one as described
  in SECURITY.md.
