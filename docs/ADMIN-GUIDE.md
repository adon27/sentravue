# Administrator guide

Applies to Sentravue 0.1.x (development preview). Features marked "not
implemented" in the README are not covered.

## Installation

1. Run `Sentravue-Setup.exe` on Windows 10/11 x64. It asks whether to
   install for **anyone using this computer** (into Program Files; needs
   administrator rights) or **only for me** (into `%LOCALAPPDATA%\Sentravue`;
   no administrator rights). Choose *anyone* on a shared CCTV desk.
   Silent install: `Sentravue-Setup.exe /S`. If version 0.1 was installed
   for one user, uninstall it first.
   Either way, all Windows accounts share one data folder,
   `%ProgramData%\Sentravue` (devices, users, recordings index, logs,
   backups). It holds the recorder passwords, so only members of the local
   Windows group **Sentravue Operators** (plus Administrators and SYSTEM) may
   use it. The installer (choose *anyone*, which runs with administrator
   rights) creates the group, adds the account that ran the installer, and
   sets the folder's permissions on every install and upgrade (see
   [Secure deployment](#secure-deployment)).
   To let another Windows account use Sentravue on this PC, as an
   administrator run:

   ```
   net localgroup "Sentravue Operators" <account> /add
   ```

   That account must then sign out of Windows and back in. Until then
   Sentravue shows a message naming the group and this command.
2. The installer adds a Start menu entry and an uninstaller. It carries
   Microsoft's WebView2 runtime installer and installs the runtime if it is
   missing (Windows 10); no internet access is needed. Windows 11 already
   includes the runtime.
3. Sentravue starts by itself when a Windows user signs in (Settings,
   "Start Sentravue when Windows starts"), and Windows restarts it after a
   crash or an update reboot. For an unattended CCTV desk, also set the PC
   to sign in automatically or keep a user signed in, and stop it from
   sleeping. See docs/SOAK-TEST.md before relying on unattended running.
4. The installer is not code-signed; Windows SmartScreen will warn. Verify
   the file's checksum against the release notes before running it.

Upgrading: run the newer installer over the existing installation. Data is
kept (it lives outside the program folder). Uninstalling removes the
program but leaves the data folder; delete
`%ProgramData%\Sentravue` yourself for a clean removal.

Upgrading from CUL VMS (this project's former name): run the Sentravue
installer, choosing *anyone using this computer*. It uninstalls CUL VMS
(keeping its data), renames `%ProgramData%\CUL VMS` to
`%ProgramData%\Sentravue` and renames the group "CUL VMS Operators" to
"Sentravue Operators", so every existing operator keeps access. Devices,
users, layouts, recordings and saved recorder passwords carry over; nothing
has to be re-entered. If the installer could not do a step (for example an
*only for me* install without administrator rights), Sentravue completes the
move at its first start; close CUL VMS first. Afterwards, an administrator
can rename the group by hand if needed:
`Rename-LocalGroup -Name "CUL VMS Operators" -NewName "Sentravue Operators"`.

Upgrading from 0.1: on first start, the database of the Windows account
that used 0.1 is moved to the shared folder, and its camera passwords are
re-encrypted so every account can use them. Start the new version first
with that same account; a note is left in the old folder. Passwords that
cannot be re-encrypted keep working for their own account only, until
they are re-entered.

Recommendation: run Sentravue under a dedicated Windows account on monitoring
workstations (camera passwords are encrypted for the Windows account).

## First start

There is no default password. The first screen creates the administrator
account (password: at least 10 characters with letters and a digit or
symbol). Keep it safe. If it is forgotten, see
[Forgotten passwords](#forgotten-passwords).

## Adding devices

Devices → **Add device**.

| Integration | Use for | What you enter |
|---|---|---|
| ONVIF | Any ONVIF camera or recorder | Address, HTTP (ONVIF) port, RTSP port, ONVIF user |
| Hikvision / Dahua | Their recorders and cameras | Address, ports, user. Then "Read channels from device" (needs ONVIF enabled) or "Generate channels" (RTSP address scheme) |
| Generic RTSP | Anything else with an RTSP address | Address, RTSP port, user; then add each channel's stream address by hand |

- **Test connection** checks reachability and, for ONVIF, the credentials,
  model and channel count. Nothing is saved by the test.
- **Read channels from device** registers one channel per video source with
  its main and sub stream and PTZ capability. It can be repeated safely:
  channels are refreshed, never duplicated, and your channel names are kept.
- Stream addresses must not contain a user name or password; credentials
  are taken from the device entry.
- A recorder is one device with many channels.

Device-side checklist: enable ONVIF (and create an ONVIF user where the
device requires one); enable RTSP; give the camera user only the rights it
needs (live view, PTZ). If a device locks accounts after failed logins,
note that Sentravue retries a rejected login only every 5 minutes.

### Groups

Create groups (site / building / floor / department / custom) in the left
panel; groups nest. Assign a device's group in its dialog or with the bulk
"Move to…" action. Deleting a group keeps its devices (they become
ungrouped). Roles can be granted access to whole groups.

### Discovery

Devices → **Discover**.

- *Find ONVIF devices* — multicast discovery on this computer's network
  segment.
- *Scan range* — only for networks you authorised in Settings → Network.
  Results marked "Port scan" are candidates identified by open ports, not
  confirmed cameras.

### Import and export

Export produces a JSON inventory (groups, devices, channels) **without
passwords**. Import skips devices that already exist and never overwrites.
Enter device passwords after importing.

## Users, roles and permissions

Users & Permissions → Roles. Built-in roles: Administrator (everything,
not editable), Operator, Viewer. Create roles as needed:

- Tick the permissions the role needs.
- Under *Camera access*, tick groups (includes sub-groups) and/or
  individual cameras. A role without "Access every camera channel" and
  without any grant sees no cameras.
- Saving a role signs out the users who hold it.

Users: set "Must change password at next sign-in" for new accounts.
Deactivate rather than delete to keep the account name reserved. The last
active administrator cannot be removed, demoted or deactivated.

### Forgotten passwords

- **An operator or viewer** forgot their password: an administrator opens
  Users & Permissions → Users, edits the account, types a new password in
  *New password* and ticks *Must change password at next sign-in*.
- **An administrator** forgot their password, or nobody who can manage users
  can sign in: on the sign-in screen choose **Forgot password?**, type the
  Sentravue user name and choose **Reset with Windows administrator
  rights…**. Windows asks for approval by an account with Windows
  administrator rights on this computer. Sentravue then shows a temporary
  password once; sign in with it and choose a new password.

The same reset from a terminal opened with *Run as administrator* (for an
*only for me* install the program is in `%LOCALAPPDATA%\Sentravue`):

```powershell
& "C:\Program Files\Sentravue\Sentravue.exe" --reset-password <user name>
```

The reset clears the account's lockout, never shows or stores the old
password, and is recorded in the audit log as `user.password_reset` with
the Windows account that approved it. It works only with Windows
administrator rights: anyone with those rights can already take over the
data folder, so it gives them nothing new. Restoring a backup does not help
with a forgotten password; it brings back the passwords of the backup.

## Settings

Settings → General. Notable items:

- **Maximum simultaneous live streams** — protects the workstation. It is
  not a limit on registered cameras. Raise it after checking Diagnostics.
- **Use main stream up to this many tiles** — larger grids use sub streams.
- **Video decoding** — hardware preferred by default, with fallback.
- **Lock session after idle minutes** — 0 disables.
- **Retention** for events and audit records.
- **Allow automatic sign-in** — on by default. When on, users may tick
  "Sign in automatically on this computer". Anyone who can use that
  Windows account then has that Sentravue user's access. Turn it off on
  shared, public or unattended computers, and do not use automatic
  sign-in for administrator accounts. Turning it off cancels every
  automatic sign-in at once. The stored secret is encrypted with DPAPI for
  the Windows account that enabled it, so copying the data folder to
  another account or computer does not carry it over.
- **Recording file length** — 30 to 600 seconds (default 120). Applies to
  the next file each recorder starts.

### Large TVs, video walls and ultrawide screens

A screen's size in inches does not matter to Sentravue; its resolution and
Windows display scaling do. A 32", 55" or 72" TV is 1920×1080 (Full HD),
3840×2160 (4K) or 7680×4320 (8K).

Settings → Display → **Interface size** is "Automatic" by default and
enlarges the interface to suit the screen, even when Windows scaling is left
at 100%:

| Screen at 100% Windows scaling | Automatic size | Looks like |
|---|---|---|
| 1920×1080 (Full HD TV) | 115% | 1670×940 |
| 2560×1440 | 150% | 1710×960 |
| 3840×2160 (4K TV) | 200% | 1920×1080 |
| 5120×2880 (5K) | 250% | 2050×1150 |
| 7680×4320 (8K TV) | 400% | 1920×1080 |
| 2560×1080, 3440×1440, 5120×1440 (ultrawide) | sized by height | 940 to 960 px tall |

For a wall-mounted TV watched from a few metres away, choose a larger size
by hand (up to 400%) until the camera names are easy to read from the desk,
or raise Windows scaling instead. Live View video always fills its tiles.
On ultrawide screens, "Stretch to fill" stops at 16:9, so pictures keep
their shape with dark bands at the sides.

## Storage and recording

Local recording needs at least one storage location: **Storage → Add
location**. Give a full folder path on a local disk or a network share
(for example `D:\CCTV` or `\\server\share\cctv`); it is created if needed
and checked for write access. Each location has:

- **Free-space reserve (GB)** — when free space falls below it, the oldest
  recordings in that location are deleted until it is restored, and a
  *Storage critical* event is raised; *Storage warning* is raised below
  twice the reserve. An unreachable folder raises *Storage critical*.
- **Keep recordings for (days)** — older recordings are deleted.

Rules are applied every five minutes, or at once with **Apply retention
now**. New files go to the first enabled location (in the order added)
that is reachable and above its reserve. A location cannot be removed
while it holds recordings; untick "Use this location for new recordings"
to stop writing to it. The folder of a location cannot be changed.

Files are stored as `<location>\channel-<id>\<YYYY-MM-DD>\<hhmmss>-<random>.mp4`, with the date and time in UTC. Do not edit or
move them by hand: playback finds files through the database, and an
edited file fails integrity verification. Each finished file's SHA-256 is
kept for verification. After a crash or power cut, files that were being
written are marked *Interrupted* at the next start and remain playable.

Recording schedules are set per camera on the **Recordings** page (see
the user guide). Recordings of a deleted camera are kept until retention
removes them and are visible only to users with access to all cameras.

Local recording has been tested with the camera simulator only, not with
real cameras; see docs/COMPATIBILITY.md.

## Backup and restore

Settings → Backup & Restore.

- **Back up now** writes a consistent copy of the database to the backups
  folder while the application runs.
- **Restore** requires your password, verifies the file, and takes effect
  at the next start. The database it replaces is kept beside it
  (`sentravue.db.before-restore-<time>`).
- To restore a backup from another computer, copy the `.db` file into the
  backups folder first (path under Settings → Diagnostics → Data folder).
  Device passwords from another Windows account cannot be decrypted; enter
  them again.

Copy backups off the machine; a backup on the same disk does not protect
against disk failure.

## Audit log

Settings → Audit Log shows sign-ins, failures, refused actions, device,
user, permission and configuration changes, discovery scans, exports and
backups. **Verify integrity** recomputes the hash chain and reports the
first altered record, if any.

## Secure deployment

- **Keep the operators group small.** Members of **Sentravue Operators** can
  read the data folder `%ProgramData%\Sentravue` directly, and with it the
  stored recorder passwords. Add only trusted desk staff, and do not loosen
  the folder's permissions.
- **Turn off automatic sign-in on shared or unattended PCs** (Settings →
  Allow automatic sign-in), and never use it for administrators.
- **Protect recordings and the database.** Recordings and the database file
  are not encrypted. Restrict storage folders with NTFS or share
  permissions, and use BitLocker on the PC.
- **Isolate the camera network.** RTSP and ONVIF traffic is not encrypted;
  keep cameras and recorders on their own VLAN.
- **Keep the audit log off the machine** if tamper evidence matters to you:
  export or back it up regularly.
- **Verify downloads.** The installer is not code-signed; check its SHA-256
  against the release notes before running it.

## Diagnostics and troubleshooting

Settings → Diagnostics shows CPU, memory, database, per-stream measured
frame rate, bitrate, lost packets, frames skipped for slow viewers and
reconnect counts.

| Symptom | Likely cause and action |
|---|---|
| Tile: "Device rejected the credentials" | Wrong user/password, or the device needs a separate ONVIF/RTSP user. Fix it in the device dialog; streams reconnect immediately. |
| Tile: "Cannot decode this stream" (H.265) | Windows has no HEVC decoder. Install the HEVC Video Extensions, or set the camera's stream (at least the sub stream) to H.264. |
| Tile: "Reconnecting… 404" | The stream address is wrong for this model. Read channels over ONVIF or correct the address. |
| Tile: "limit of N simultaneous live streams" | Raise the limit in Settings or show fewer cameras. |
| "Read channels" fails, RTSP port reachable | ONVIF disabled on the device, wrong HTTP port, or no ONVIF user. |
| Choppy video on large grids | Check Diagnostics: "skipped for slow viewers" rising means decoding cannot keep up — use sub streams, a smaller grid, or a faster GPU. "Lost packets" rising means a network problem. |
| ONVIF discovery finds nothing | Devices are on another VLAN (multicast does not cross routers), or a firewall blocks UDP 3702. |

Logs are in the log folder shown in Diagnostics (14 daily files kept).
They never contain passwords. Set `SENTRAVUE_LOG=debug` before starting for
more detail.
