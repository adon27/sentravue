# retina 0.4.22, patched for Sentravue

Source: the `retina` crate, version 0.4.22, exactly as published on
crates.io (<https://crates.io/crates/retina>, repository
<https://github.com/scottlamb/retina>), copied unchanged except for the
lines marked `Sentravue patch`.

Licence: `MIT OR Apache-2.0`, as stated in this crate's `Cargo.toml` and
`README.md`. Sentravue uses it under those terms. The crates.io package does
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
  `password_client`). Sentravue sets it only for a device whose HTTP API was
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
- `src/client/rtp.rs` (`rtp_validate`), Hikvision recorder playback over TCP:
  - The ssrc and sequence number named in the PLAY response's RTP-Info are
    only an expectation until the first RTP packet arrives; that packet sets
    them (.228, 18 Nov 2026). Test `play_response_expectation_yields_to_the_first_packet`.
  - One early sequence-number restart within the first 4 packets is
    followed (.228, 18 Nov 2026: one packet numbered 1, then an unrelated
    number). Test `hikvision_single_early_restart_is_still_followed`.
  - Packets of another payload type with the stream's own ssrc are skipped
    once the stream's payload type has been seen (.227, a DS-7A08HQHI-K1,
    19 Nov 2026). That DVR interleaves private data (payload type 112) on the
    video's channel, with the video's ssrc and its own sequence numbers
    (1, 2, 3, …). Taken as video, each looked like a large loss, so every
    playback ended with "Out-of-order packet or large loss" and reconnected
    forever. Before any packet of the declared payload type, behaviour is
    unchanged; a packet of the stream's own payload type out of sequence is
    still an error. Tests `hikvision_private_data_packets_are_skipped`,
    `other_payload_types_before_any_video_are_handled_as_before`,
    `an_own_payload_type_packet_out_of_sequence_is_still_an_error`.

## Running this copy's tests

The crates.io package leaves out the `mylog` test logger, so `cargo test`
here does not build as published. To run the tests, temporarily make
`init_logging` in `src/testutil.rs` a no-op, run `cargo test --lib`, and put
the file back. On 19 Nov 2026 that gave 207 passed and 50 failed; the same 50
fail on the unmodified copy (their fixtures do not parse as stored here), so
they say nothing about the Sentravue edits.

## Keeping it current

When updating retina, re-apply the marked edits (including the Digest-only `http-auth` features in `Cargo.toml`; `src-tauri/src/stream/rtsp.rs` test `basic_challenge_gets_no_password` checks it), or drop this copy
and the `[patch.crates-io]` entry in `src-tauri/Cargo.toml` if upstream adds
an equivalent option.
