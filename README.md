# CUL VMS

**CUL VMS** — an open-source video
management and CCTV surveillance application for Windows.

Developed by **ADON DOMINIC** (creator, lead developer and maintainer).
Licensed under the [Apache License 2.0](LICENSE).

> **Status: release candidate 0.1.0 RC2, for the on-site live test.**
> The following are implemented and covered by automated tests against
> camera and recorder simulators:
>
> - live view
> - Dahua and Hikvision recorder drivers
> - recorder playback and export
> - local recording and storage management
> - online/offline status, recorder alarms and the recording health check
> - time sync, users/permissions and administration
>
> **No real camera or recorder has been tested yet.** Not
> production-verified until [docs/LIVE-TEST-CHECKLIST.md](docs/LIVE-TEST-CHECKLIST.md)
> passes on site; see [docs/audit/READINESS.md](docs/audit/READINESS.md) and
> [Project status](#project-status).

> CUL VMS is an independent project. It is not an official product of, nor
> endorsed by, the institution. See [COPYRIGHT.md](COPYRIGHT.md).

## What it does today

- **Live view** — 1/4/9/16/25/36/64-tile and custom grids (up to 16×16),
  drag and drop, maximise, full screen, snapshots, saved/shared/favourite
  layouts, keyboard shortcuts, automatic main/sub stream selection.
- **Devices** — ONVIF, generic RTSP, and Dahua (HTTP CGI) and Hikvision
  (ISAPI) recorder drivers. Groups (site/building/floor/department),
  connection test, channel import from the recorder (automatic when it comes
  online), SmartPSS and iVMS-4200 device-list import, LAN discovery, bulk
  operations, inventory import/export (never containing passwords).
- **Monitoring** — real-time online/offline status for every recorder,
  recorder alarm events (video loss, tamper, disk errors and others),
  automated recording health checks that report a recorder that is not
  recording, and recorder time sync (once or daily, or NTP).
- **Discovery** — ONVIF WS-Discovery, and port scanning restricted to
  private networks an administrator has explicitly authorised.
- **Recording** — manual, continuous and weekly-scheduled recording to
  local or network folders, stored as received (no re-encoding) in MP4
  files with SHA-256 integrity checks; retention by age and free space;
  crash recovery.
- **Playback** — local recordings on a 24-hour timeline: seek, 0.25×–16×,
  frame stepping, snapshot, export. Recordings stored on Dahua and Hikvision
  recorders: search, playback with speed control, and clip export.
- **PTZ** — pan/tilt/zoom, presets and preset tours through ONVIF.
- **Events** — device offline/online, video loss/restored, rejected
  credentials, stream errors; history, search, acknowledgement, alerts.
- **Security** — no default password, Argon2id password hashes, role-based
  permissions with per-camera and per-group scope, idle locking, camera
  passwords encrypted with Windows DPAPI, hash-chained append-only audit log,
  optional automatic sign-in that an administrator can disable.
- **Administration** — settings, database backup/restore, diagnostics with
  measured stream statistics.

There is no application-imposed limit on registered devices or channels.
How many streams play smoothly at once depends on the computer and network.

## Architecture in one paragraph

A Rust engine owns every camera connection (RTSP/RTP), reconnection,
fan-out, backpressure and health. The React UI talks to it through
permission-checked commands. Encoded video reaches the UI over a
loopback-only WebSocket protected by single-use tickets and is decoded by
the operating system's codecs (hardware-accelerated where available) via
WebCodecs. No FFmpeg and no manufacturer SDK is bundled.
Details: [ARCHITECTURE.md](ARCHITECTURE.md), [docs/DECISIONS.md](docs/DECISIONS.md).

## Download

The Windows installer is published on the
[Releases page](https://github.com/adon27/CUL-VMS/releases), together with
the changelog for each version.

| Version | Type | Installer | SHA-256 |
|---|---|---|---|
| [0.1.0 RC2](https://github.com/adon27/CUL-VMS/releases/tag/v0.1.0-rc.2) | Pre-release, for the on-site live test; security fixes | `CUL.VMS_0.1.0_x64-setup.exe` (213.47 MiB) | `44E266B9304FDD1D5A4180B4C87A08561907BB2996772566F9E2CE41F20EB160` |
| [0.1.0 RC1](https://github.com/adon27/CUL-VMS/releases/tag/v0.1.0-rc.1) | Superseded by RC2 | `CUL.VMS_0.1.0_x64-setup.exe` | `5045C9F7F57088C80180977B89275AAC90192AC25EC36A28626F6865F388730D` |

Check the file before running it:

```powershell
Get-FileHash -Algorithm SHA256 .\CUL.VMS_0.1.0_x64-setup.exe
```

Run the installer and choose **Anyone who uses this computer**; Windows asks
for administrator approval. Only members of the local Windows group
**CUL VMS Operators** can then use CUL VMS on that PC; the installer adds
the account that ran it (see docs/ADMIN-GUIDE.md to add others). The WebView2 runtime is included, so no internet
connection is needed. Do not install an older build over a newer one: the
newer build upgrades the database, and older builds then refuse to start.
Before testing on site, read
[docs/LIVE-TEST-CHECKLIST.md](docs/LIVE-TEST-CHECKLIST.md) and
[docs/audit/READINESS.md](docs/audit/READINESS.md).

## Build and run

Requirements: Windows 10/11 x64, Rust (stable, ≥ 1.96), Node.js ≥ 20,
Visual Studio 2022 Build Tools (C++ workload with Windows SDK).

```bash
npm ci
npm run tauri dev
```

Installer: `npm run tauri build` (output in `src-tauri/target/release/bundle/nsis`).
Full instructions: [BUILD.md](BUILD.md). Tests: [TESTING.md](TESTING.md).

## Documentation

| Document | Contents |
|---|---|
| [USER-GUIDE.md](docs/USER-GUIDE.md) | Using live view, recording, playback, PTZ, events |
| [ADMIN-GUIDE.md](docs/ADMIN-GUIDE.md) | Installation, devices, users, storage, backup |
| [COMPATIBILITY.md](docs/COMPATIBILITY.md) | Device compatibility matrix |
| [NETWORK-REQUIREMENTS.md](docs/NETWORK-REQUIREMENTS.md) | Ports, firewalls, remote access |
| [SECURITY.md](SECURITY.md) | Security model and reporting |
| [docs/SECURITY-ASSESSMENT.md](docs/SECURITY-ASSESSMENT.md) | Current assessment and findings |
| [docs/PROGRESS.md](docs/PROGRESS.md) | Engineering progress report |
| [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md), [SBOM.md](SBOM.md) | Dependencies and licences |

## Project status

Classification used throughout the documentation:

| Area | Status |
|---|---|
| Device management, groups, import/export | Implemented, hardware validation pending |
| Dahua / Hikvision recorder drivers, SmartPSS / iVMS-4200 import, LAN discovery | Implemented, simulator-tested; hardware validation pending |
| Device supervisor: real-time online/offline status, automatic channel import | Implemented, simulator-tested; hardware validation pending |
| Recorder time sync (once, daily, NTP) | Implemented, simulator-tested; hardware validation pending |
| ONVIF discovery, probing, PTZ | Implemented, hardware validation pending |
| RTSP live view (H.264) | Implemented, hardware validation pending |
| H.265 / MJPEG live view | Implemented; H.265 decoder check at start-up; **no H.265 stream tested yet** |
| Events and alarms (system-generated) | Implemented, hardware validation pending |
| Dahua / Hikvision recorder alarm events | Implemented, unit-tested only; hardware validation pending |
| Recording health check (reports recorders not recording) | Implemented, unit-tested only; hardware validation pending |
| ONVIF camera event subscription, motion events | Not implemented |
| Users, permissions, audit, credential protection | Implemented and tested |
| Dashboard, settings, backup/restore, diagnostics | Implemented and tested |
| Local recording, storage management, retention | Implemented, tested with the simulator only (H.264); hardware validation pending |
| Playback of local recordings | Implemented, tested with the simulator only (H.264); hardware validation pending |
| Playback and clip export from Dahua / Hikvision recorders | Implemented, simulator-tested (Dahua path; Hikvision URL only); hardware validation pending |
| Playback from cameras through ONVIF Profile G | Not implemented |
| Event-triggered recording | Not implemented |
| Audio | Not implemented |
| Multi-monitor video walls | Not implemented (single window, full screen) |
| Dahua / Hikvision SDK integration | Not implemented (licensing; see docs/DECISIONS.md D8) |
| Application auto-update | Not implemented |
| Installer | [v0.1.0-rc.2](https://github.com/adon27/CUL-VMS/releases/tag/v0.1.0-rc.2) published; installed and smoke-tested on a test PC (docs/PROGRESS.md) |
| Reliability (autostart, crash restart, WebView2 recovery, data-folder lock) | Implemented, verified on an installed build |

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
Security issues: [SECURITY.md](SECURITY.md).
