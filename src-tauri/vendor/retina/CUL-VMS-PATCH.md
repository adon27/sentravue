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
  and Hikvision recorders use Digest for RTSP.
- `Cargo.toml` and `src/client/mod.rs` (18 Nov 2026): `basic-scheme` is
  built too, but a `Basic` challenge is answered only when the session sets
  `SessionOptions::allow_basic_auth(true)` (off by default; see
  `password_client`). CUL VMS sets it only for a device whose HTTP API was
  seen offering nothing but Basic (very old Dahua firmware: .63 on site
  refuses Digest on HTTP and RTSP alike, so its recordings could not be
  played). Every other device still gets Digest only.

- `src/rtsp/msg.rs` and `src/client/mod.rs`: header `RATE_CONTROL`
  ("Rate-Control") and `PlayOptions::no_rate_control()`; when set, `play()`
  sends `Rate-Control: no`, which Dahua recorders take as "send every frame
  as fast as the connection allows". Used only for clip exports; not set for
  live video or on-screen playback.

- `src/codec/h265.rs`: fragments of filler data (`FD_NUT`) inside a key
  frame are dropped instead of being treated as a broken picture. Some
  Dahua recorders send them, and the published crate then discarded the
  key frame.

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
