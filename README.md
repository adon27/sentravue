<div align="center">

<img src="assets/icon-source.png" alt="Sentravue" width="96" height="96">

# Sentravue

**Open-source video management for Dahua and Hikvision recorders.**

A free Windows alternative to SmartPSS, KVMS Pro and iVMS-4200: one desktop app
for live view, playback, PTZ, recording and alarms across mixed fleets of NVRs,
DVRs and IP cameras.

[![CI](https://github.com/adon27/sentravue/actions/workflows/ci.yml/badge.svg)](https://github.com/adon27/sentravue/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
![Platform: Windows 10/11 x64](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20x64-0078D6)
[![Latest release](https://img.shields.io/github/v/release/adon27/sentravue?include_prereleases&label=release)](https://github.com/adon27/sentravue/releases/latest)

**[Download for Windows](https://github.com/adon27/sentravue/releases/latest)** · [Website](https://adon27.github.io/sentravue/)

</div>

![Sentravue home screen: system overview, modules and today's activity](docs/screenshots/home.png)

> [!NOTE]
> **Independent project, written from scratch.** Sentravue is not
> affiliated with, endorsed by or connected to Dahua Technology, Hikvision or
> any other manufacturer. It contains no code from SmartPSS, KVMS Pro,
> iVMS-4200 or any vendor SDK. It talks to devices through their documented
> or publicly described protocols, and it uses open-source libraries under
> their own licences (see [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)).
> Product names are trademarks of their owners and are used only to describe
> compatibility.

---

## Why Sentravue

Sites that grow over the years end up with recorders from more than one
vendor, and with one vendor client per brand: SmartPSS for Dahua, iVMS-4200
for Hikvision, KVMS Pro for others. Operators switch between windows, each
with its own device list, layouts and users.

Sentravue talks to all of them directly, over their own HTTP APIs, RTSP, the
Dahua private protocol and ONVIF, with no manufacturer SDK, and puts every
camera in one window with one set of users, permissions and alarms.

- **One client for mixed fleets.** Dahua NVRs and XVRs (including older HCVR
  firmware), Hikvision NVRs and DVRs, ONVIF cameras and plain RTSP streams.
- **Bring your existing setup.** Imports the device lists exported by SmartPSS
  and iVMS-4200, and finds recorders on the LAN with ONVIF, Dahua and
  Hikvision discovery. See [Moving from SmartPSS](docs/SMARTPSS-TO-SENTRAVUE.md).
- **No vendor lock-in.** Apache-2.0, no account, no cloud, no telemetry. Video
  never leaves your network.
- **Built for a CCTV desk.** Starts with Windows, restarts itself after a crash
  or update reboot, recovers dropped streams, and runs unattended for weeks.

## Features

| Area | What you get |
|---|---|
| **Live view** | 1 to 64 tiles and custom grids up to 16×16, drag and drop of a camera or a whole recorder, saved and shared layouts, full screen, digital zoom, snapshots, automatic main/sub stream choice, camera tours on a schedule |
| **Playback** | Recordings stored on Dahua and Hikvision recorders: search by day, 1/4/9/16 synchronised windows on one timeline, 0.25×–16×, pause and frame step, clip export with parallel download |
| **PTZ** | Pan, tilt, zoom, presets and tours through ONVIF and through Dahua recorders |
| **Devices** | Automatic device-type detection, channel import, groups by site/building/floor, bulk operations, recorder time sync (once, daily or NTP), inventory import/export without passwords |
| **Monitoring** | Real-time online/offline status, recorder alarms (video loss, tamper, disk errors), a health check that reports recorders that stopped recording, alert rules you choose |
| **Local recording** | Manual, continuous and scheduled recording to local or network folders, stored as received in MP4 with SHA-256 integrity checks, retention by age and free space |
| **Security** | No default password, Argon2id hashes, roles with per-camera and per-group scope, idle lock, recorder passwords encrypted with Windows DPAPI, hash-chained audit log |
| **Administration** | Database backup and restore, diagnostics with measured stream statistics, a Windows group that controls who may use the app on each PC |

There is no limit on devices or channels. How many streams play smoothly at
once depends on the PC and the network.

## Screenshots

**Live view:** 16 cameras of one recorder, decoded in real time.

![Live view with a 4×4 grid of cameras](docs/screenshots/live-view.png)

**Devices:** every recorder with its status, model, ports and channels.

![Device list](docs/screenshots/devices.png)

**PTZ:** pan, tilt, zoom and presets beside the live picture.

![PTZ controls](docs/screenshots/ptz.png)

<sub>Screenshots show the built-in camera simulator (`tests/camsim`) playing public-domain
photographs ([credits](docs/PICTURE-CREDITS.md)), captured full screen at 2560×1440 by
`node scripts/e2e/ui-e2e.mjs --fullscreen --photos <folder>`.</sub>

## How it works

A Rust engine owns every camera connection (RTSP/RTP and the Dahua TCP 37777
fallback), reconnection, fan-out and health checks. The React interface talks
to it through permission-checked commands. Video reaches the interface over a
loopback-only WebSocket with single-use tickets and is decoded by Windows'
own codecs, hardware-accelerated where available, through WebCodecs. No
FFmpeg and no manufacturer SDK is bundled.

## Install

Download `Sentravue-Setup.exe` and `SHA256SUMS.txt` from the
[latest release](https://github.com/adon27/sentravue/releases/latest). Check the
installer before running it. The hash must match the line for
`Sentravue-Setup.exe` in `SHA256SUMS.txt`:

```powershell
Get-FileHash -Algorithm SHA256 .\Sentravue-Setup.exe
```

Choose **Anyone who uses this computer** and approve the administrator prompt.
Only members of the local Windows group **Sentravue Operators** can use
Sentravue on that PC; the installer adds the account that ran it. The WebView2
runtime is bundled, so no internet connection is needed. See the
[Administrator guide](docs/ADMIN-GUIDE.md) to add operators and recorders.

> Upgrading from **CUL VMS**, this project's former name? Install Sentravue
> over it. The installer retires the old app and keeps your devices, users,
> layouts, recordings and saved recorder passwords.

## Build from source

Requirements: Windows 10/11 x64, Rust 1.96 or newer, Node.js 20 or newer,
Visual Studio 2022 Build Tools (C++ workload with the Windows SDK).

```powershell
npm ci
npm run tauri dev      # run in development
npm run tauri build    # installer in src-tauri/target/release/bundle/nsis
```

Full instructions: [BUILD.md](BUILD.md). Running the tests: [CONTRIBUTING.md](CONTRIBUTING.md).

## Project status

Sentravue **1.4** is the current release. It has run day to day on a
CCTV desk with Dahua and Hikvision recorders. What each area has been tested
with is listed below.

| Area | Status |
|---|---|
| Live view, devices, groups, discovery, SmartPSS / iVMS-4200 import | Implemented; used with real Dahua and Hikvision recorders |
| Recorder playback and clip export (Dahua, Hikvision) | Implemented; used with real recorders |
| PTZ (ONVIF, Dahua recorders) | Implemented; used with real PTZ cameras |
| Online/offline status, recorder alarms, recording health check | Implemented |
| Local recording, retention, playback of local files | Implemented; tested with the simulator (H.264) |
| Users, permissions, audit log, backup and restore | Implemented and tested |
| H.265 live view | Implemented; needs HEVC support in Windows |
| ONVIF motion events, event-triggered recording, audio | Not implemented |
| ONVIF Profile G playback from cameras | Not implemented |
| Automatic updates | Not implemented |

Per-device results: [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).

## Documentation

| Document | Contents |
|---|---|
| [User guide](docs/USER-GUIDE.md) | Live view, playback, PTZ, recording, events |
| [Administrator guide](docs/ADMIN-GUIDE.md) | Installation, devices, users, storage, backup |
| [Moving from SmartPSS](docs/SMARTPSS-TO-SENTRAVUE.md) | Where each SmartPSS task lives in Sentravue |
| [Compatibility](docs/COMPATIBILITY.md) | Device and protocol support |
| [Network requirements](docs/NETWORK-REQUIREMENTS.md) | Ports, firewalls, remote sites |
| [Soak test](docs/SOAK-TEST.md) | Running unattended for weeks |
| [Security policy](SECURITY.md) | How to report a vulnerability |
| [Secure deployment](docs/ADMIN-GUIDE.md#secure-deployment) | Hardening a Sentravue PC |
| [Third-party licences](THIRD_PARTY_LICENSES.md), [SBOM](SBOM.md) | Dependencies |

## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md)
and the [Code of Conduct](CODE_OF_CONDUCT.md) first. Report security issues
privately as described in [SECURITY.md](SECURITY.md).

## License

Copyright (c) 2026 ADON DOMINIC. Licensed under the [Apache License 2.0](LICENSE).

Sentravue is an independent project, written from scratch. It is not affiliated
with, endorsed by or connected to Dahua Technology, Hangzhou Hikvision Digital
Technology or any other manufacturer, and contains no code from their software.
SmartPSS, KVMS Pro, iVMS-4200, Dahua, Hikvision and ONVIF are trademarks of
their respective owners and are named only to describe compatibility.
