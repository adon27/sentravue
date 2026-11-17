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
- `Cargo.toml`: the `http-auth` dependency is built with
  `default-features = false, features = ["digest-scheme"]`, so the client
  answers only Digest challenges. A camera or any host answering at its
  address that asks for `Basic` gets no credentials (the session fails with
  an authentication error) instead of the password in plain text. Dahua
  and Hikvision recorders use Digest for RTSP. This matches the HTTP side
  of CUL VMS, which never sends Basic (`src/devices/onvif/digest.rs`).

- `src/codec/h265.rs`: public `parameters_from_vps_sps_pps`, the H.265
  counterpart of the published `h264::parameters_from_sps_and_pps`. The
  Dahua private-protocol source (`src-tauri/src/stream/dvrip.rs`) gets its
  parameter sets in-band and needs the same decoder configuration that
  RTSP video gets.
- `src/codec/h265.rs` (`push_inner`): RTP packets whose payload is shorter
  than a NAL header, and aggregated units of that size, are skipped instead
  of failing with "Short NAL". Hikvision DS-7A08HQHI-K1 DVRs send them, and
  each one ended the session (test `short_packets_are_skipped`).

## Keeping it current

When updating retina, re-apply the marked edits (including the Digest-only `http-auth` features in `Cargo.toml`; `src-tauri/src/stream/rtsp.rs` test `basic_challenge_gets_no_password` checks it), or drop this copy
and the `[patch.crates-io]` entry in `src-tauri/Cargo.toml` if upstream adds
an equivalent option.
