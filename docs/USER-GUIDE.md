# User guide

For operators. Applies to Sentravue 0.1.x (development preview). What you
can see and do depends on the role your administrator gave you.

## Signing in and locking

Sign in with your Sentravue user name and password. After five wrong
passwords the account is locked for 15 minutes. Forgot your password? Choose
**Forgot password?** on the sign-in screen: an administrator can set a new
one for you, and a Windows administrator of the computer can reset any
account, including an administrator's.

Lock the screen with the padlock button at the bottom left whenever you
leave the workstation; it also locks by itself after a period without
input. Video stops while locked. Unlock with your password.

Change your password with the key button at the bottom left.

### Signing in automatically

If your administrator allows it, the sign-in screen has a tick box
**Sign in automatically on this computer**. With it ticked, Sentravue opens
signed in as you the next time it starts on this computer, under the same
Windows account, without asking for a password.

Use it only on a computer and Windows account that nobody else uses:
**anyone who can use that Windows account gets your Sentravue access**.
The idle lock still applies, and unlocking still needs your password.

Automatic sign-in ends when you sign out with the sign-out button, when
your password is changed or reset, when your account is deactivated, or
when an administrator turns the option off. Only one user per computer
can have it; ticking it for another user replaces the previous one.

## Live View

### Showing cameras

- The left panel lists the cameras you may view, by group and device. Type
  in the search box to filter.
- **Double-click** a camera to put it in the selected (or next free) tile,
  or **drag** it onto a tile. Dropping onto an occupied tile replaces it.
- **Drag a tile** onto another to swap them.
- A camera appears once per layout.

### Layouts

Toolbar buttons 1, 4, 9, 16, 25, 36, 64 choose the grid; **Custom** sets
any rows × columns up to 16 × 16. Cameras stay in order when the grid
changes.

- **Save** (disk icon) stores the arrangement under a name. Tick
  *Favourite* to list it first; *Shared* (if permitted) makes it available
  to everyone.
- Pick a saved layout from the drop-down to restore it. The star toggles
  favourite; the bin deletes the layout (cameras stay on screen).
- Your current arrangement is remembered between sessions on this computer.

Sentravue starts in full screen. **F11** leaves and returns to full screen;
**Alt+F4** closes it (it asks first).

### Working with a tile

| Action | Mouse | Keyboard |
|---|---|---|
| Select | Click | Arrow keys |
| Maximise / restore | Double-click | Enter / Esc |
| Snapshot | Right-click → Capture snapshot, or camera button | S |
| Remove from view | Right-click → Remove | Delete |
| Main / sub stream | Right-click → Switch to… | – |
| PTZ | Right-click → Open PTZ controls | – |
| Full screen | Expand button | F (Esc to leave) |
| Information overlay | (i) button | I |
| Layout presets | Buttons | 1–7 |

Snapshots are saved as JPEG in your Downloads folder and need the export
permission.

### Stream quality

"Stream: automatic" uses the sharper **main** stream for a maximised
camera and small grids, and the lighter **sub** stream for large grids.
You can force main or sub for everything, or per tile from the right-click
menu. Many main streams at once can overload the computer or network.

### What the tile tells you

The dot beside the camera name: green = live, amber = connecting or
reconnecting, red = problem. With the information overlay on, a live tile
shows codec, resolution, displayed frame rate and stream.

| Message | Meaning |
|---|---|
| Connecting | Contacting the camera. |
| Reconnecting | The picture was lost; Sentravue retries automatically, with growing pauses. The reason is shown. |
| Device rejected the credentials | Tell an administrator; the stored camera password is wrong. Retries are slow on purpose. |
| Cannot decode this stream | The computer lacks a decoder for this video format (usually H.265). |
| Stream unavailable | The address or format is unusable; the reason is shown. |

**Retry now** forces an immediate attempt.

Only cameras on screen are streamed. Minimising the window for more than a
few seconds pauses video; it resumes when you return.

## PTZ

Choose a camera at the top right (only PTZ-capable cameras are listed).

- **Hold** an arrow to move; release to stop. The red square is an
  explicit stop. Hold the magnifiers to zoom. Set the speed with the slider.
- **Presets**: click a name to go there. Type a name and **Save** to store
  the current position. The bin deletes a preset from the camera.
- **Preset tour**: with two or more presets, set the dwell time and start
  the tour. It runs only while the PTZ page is open and stops when you move
  the camera by hand.

Focus and iris are not available.

## Events & Alarms

The list shows what happened: devices going offline or coming back, video
loss and recovery, rejected camera logins and stream errors. Critical
events also pop up at the bottom right, with a sound if enabled. The
number on the menu item counts unacknowledged events (red when any is
critical).

- Filter by text, type, severity, time range, or unacknowledged only.
- Click a row for details. **Acknowledge** (tick) records that you have
  seen it; "Acknowledge all" needs access to all cameras.

Motion and other alarms raised by the cameras themselves are not collected
in this version.

## Dashboard

Totals of devices and cameras with their state, active streams and their
combined bitrate, open alerts, recent events, and the computer's CPU,
memory and disk usage. Values refresh every few seconds.

## Recordings

Needs the "Start, stop and schedule local recording" permission. Video is
stored exactly as the camera sends it (no re-encoding), in standard MP4
files of a few minutes each.

**Schedules** lists your cameras with their schedule and what each is
doing now:

- **Record now** starts a manual recording; **Stop** ends it. A
  recording started by a schedule cannot be stopped here; change the
  schedule instead.
- The pencil button opens the schedule: **Off**, **Continuous**, or a
  **Weekly schedule** of time ranges per day (in this computer's local
  time; an end time of 00:00 means midnight). Choose the main stream for
  full quality or the sub stream for much smaller files.
- If no storage location is usable, a warning says so and nothing can be
  recorded until an administrator fixes it.

**Recorded files** (also needs the playback permission) lists the files of
a day. **Verify integrity** (shield button) checks a file against the
checksum taken when it was finished: *Complete* means unchanged;
*Damaged* means the file changed or its structure is broken; *Interrupted*
means the program or computer stopped while recording, and the file plays
up to the last second or two before that; *File missing* means it is no
longer in storage. Tick files and press **Delete** to remove them
permanently; deletions are audited.

## Playback

Needs the "Search and play back recordings" permission. Plays recordings
made by this computer. Playback of recordings held on NVRs or cameras is
not available in this version.

1. Choose the camera and day (the arrows move a day back or forward).
2. The timeline shows the day's recordings in 24 hours. Click a time to
   play from there; clicking a gap starts at the next recording.
3. Playback continues into the next file automatically.

Controls: Play/Pause (Space), back/forward 10 seconds (Shift+Left/Right),
previous/next frame (`,` and `.`), speed from 0.25× to 16×.
With the "Export video and snapshots" permission, **Snapshot** saves the
current picture to your Downloads folder and **Export file** copies the
whole recording file into the Sentravue exports folder (the message shows
where); exports are audited.

Playing a file needs the matching Windows video codec. H.264 is built
into Windows; H.265 needs the HEVC Video Extensions from the Microsoft
Store. If it is missing, the player says so.

## Not available in this version

Playback from NVRs and cameras, event-triggered recording, audio, video
walls across several monitors, and camera-generated alarms.
