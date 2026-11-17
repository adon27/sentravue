# retina 0.4.22, patched for CUL VMS

Source: the `retina` crate, version 0.4.22, exactly as published on
crates.io (<https://crates.io/crates/retina>, repository
<https://github.com/scottlamb/retina>), copied unchanged except for the
lines marked `CUL VMS patch`.

Licence: `MIT OR Apache-2.0`, as stated in this crate's `Cargo.toml` and
`README.md`. CUL VMS uses it under those terms. The crates.io package does
not include the licence files themselves; the full texts are in the
upstream repository (`LICENSE-MIT.txt`, `LICENSE-APACHE.txt`).

## Why

Recorder playback speed is set with the RTSP `Scale` header on `PLAY`
(RFC 2326, section 12.34). retina 0.4.22 has no way to send it. Both
recorder families on site (Dahua, Hikvision) document `Scale` for RTSP
playback.

## Change

- `src/rtsp/msg.rs`: header name constant `SCALE` ("Scale").
- `src/client/mod.rs`: `PlayOptions::scale(f32)`; when set, `play()` sends
  `Scale: <value>` with the `PLAY` request. Nothing changes when it is not
  set, so live video behaves exactly as with the published crate.

## Keeping it current

When updating retina, re-apply the three marked edits, or drop this copy
and the `[patch.crates-io]` entry in `src-tauri/Cargo.toml` if upstream adds
an equivalent option.
