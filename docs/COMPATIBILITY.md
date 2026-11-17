# Device compatibility

## Read this first

**No physical camera, NVR or DVR has been tested with CUL VMS yet.** Every
entry below is "implemented, hardware validation pending": the code exists
and passes tests against the project's simulator, which is not evidence
that a given product works. Do not treat this page as a compatibility
guarantee. When you test a device, add a row to the validation log.

Statuses used:

- **Validated** — tested on the named model and firmware (see log).
- **Implemented, hardware validation pending** — code exists, simulator
  tests pass, no real device tested.
- **Not implemented**.

## Function matrix by integration

| Function | ONVIF | Hikvision | Dahua | Generic RTSP |
|---|---|---|---|---|
| Add by address | Pending | Pending | Pending | Pending |
| WS-Discovery | Pending | Pending (if ONVIF enabled) | Pending (if ONVIF enabled) | – |
| Device identity (model, firmware, serial) | Pending | Pending via ONVIF | Pending via ONVIF | Not available |
| Channel discovery | Pending (media profiles) | Pending: ONVIF, or generated addresses | Pending: ONVIF, or generated addresses | Manual entry |
| Live main / sub stream | Pending | Pending | Pending | Pending |
| RTSP over TCP | Pending | Pending | Pending | Pending |
| RTSP over UDP | Implemented, untested | Implemented, untested | Implemented, untested | Implemented, untested |
| H.264 | Pending (simulator-tested) | Pending | Pending | Pending |
| H.265 | Implemented, untested; needs HEVC support in Windows | same | same | same |
| MJPEG | Implemented, untested | – | – | Implemented, untested |
| Audio | Not implemented | Not implemented | Not implemented | Not implemented |
| PTZ move / zoom / presets | Pending (ONVIF PTZ) | Pending via ONVIF | Pending via ONVIF | Not available |
| PTZ focus / iris | Not implemented | Not implemented | Not implemented | Not available |
| Device events (motion, alarms) | Not implemented | Not implemented | Not implemented | Not available |
| Local recording of the camera's stream | Pending (simulator-tested, H.264) | Pending | Pending | Pending |
| Recorder playback / recording search | Not implemented | Not implemented | Not implemented | Not available |
| Proprietary SDK features | – | Not implemented | Not implemented | – |

"Pending" = implemented, hardware validation pending.

## How each integration works

### ONVIF

Standards-based SOAP: `GetSystemDateAndTime`, `GetCapabilities` (fallback
`GetServices`), `GetDeviceInformation`, `GetProfiles`, `GetStreamUri`, and
PTZ `ContinuousMove`, `Stop`, `GetPresets`, `GotoPreset`, `SetPreset`,
`RemovePreset`. Authentication: WS-Security UsernameToken digest with
device clock compensation, plus HTTP Digest when the device asks for it.
This corresponds to the live-view and PTZ parts of Profile S. Profile T
(Media2) and Profile G (recording search/replay) are **not** implemented.

One channel is created per video source; the highest-resolution profile
becomes the main stream and the lowest the sub stream.

Typical device-side requirements: ONVIF must be enabled, and on many
devices (Hikvision in particular) a separate ONVIF user must be created.

### Hikvision and Dahua

No manufacturer SDK is used (see [DECISIONS.md](DECISIONS.md) D8). These
integrations are:

1. RTSP with the manufacturer's documented address scheme
   ("Generate channels"):
   - Hikvision: `rtsp://<host>:554/Streaming/Channels/<channel>01` (main), `…02` (sub)
   - Dahua: `rtsp://<host>:554/cam/realmonitor?channel=<n>&subtype=0` (main), `subtype=1` (sub)
2. ONVIF, when enabled on the device, for identity, channel discovery and PTZ.

Address schemes differ between product generations; if generated addresses
do not play, read the channels over ONVIF or enter the addresses from the
device's documentation. RTSP streaming working does **not** make a device
"fully compatible": playback, events and configuration are not covered.

### Generic RTSP

Any device with an RTSP address. Enter each stream address without
credentials. No discovery, identity or PTZ.

## Known technical limits

- Video codecs: H.264 (all profiles the Windows decoder supports), H.265
  only where Windows has HEVC decoding (GPU support or the HEVC Video
  Extensions), MJPEG. Other codecs (MPEG-4 Part 2, H.264 SVC, "Smart"
  codec extensions that break standard syntax) are not supported.
- RTSP over TLS (`rtsps://`) is not supported.
- RTP over UDP has no reorder buffer; use TCP across VLANs or Wi-Fi.
- Devices that require proprietary login (SDK-only recorders with RTSP and
  ONVIF disabled) cannot be used.

## Validation log

| Date | Maker / model | Firmware | Integration | Functions tested | Result | Tester |
|---|---|---|---|---|---|---|
| – | (none yet) | | | | | |

Simulator (`tests/camsim`, not a real device): H.264 live main/sub, Digest
authentication, reconnection, ONVIF probe, PTZ commands — pass (see
docs/PROGRESS.md).
