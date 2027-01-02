# Auto-update

Sentravue can check for a newer release, download it in the background, and
apply it on a user-initiated restart — so a 24/7 live-view session is never
interrupted mid-stream. It is built on [`tauri-plugin-updater`] and checks
**GitHub Releases**.

This page is the operator/maintainer setup. The mechanism ships **disabled**:
a default build carries no updater configuration and does nothing, exactly as
before. It turns on only once the release is configured with a signing key and
the public key is committed (below).

## What ships today

- **Protocol handshake (done).** The service and each per-user client are one
  binary that picks its mode at launch. An update replaces the machine-wide
  service and, separately, each client process, so after an update an old client
  can briefly talk to a new service (or the reverse). `wire::PROTOCOL_VERSION`
  is exchanged as the first frame on every control-pipe connection; a mismatch
  is rejected with a clear "relaunch the client" error instead of letting a
  changed frame layout be misread. **Bump `PROTOCOL_VERSION` on any
  incompatible change** to the wire framing *or* to a command's `args`/reply
  shape.
- **Embedded-app updater (scaffolded).** The Rust side (`api::update`) checks on
  launch and then daily, emits `vms://update-available` for the UI banner, and
  `update_apply` downloads, finishes recordings + checkpoints the database, then
  hands off to the signed installer. It is gated on `settings.manage`.

## Not yet built (later, service-install phase)

- **Service stop → replace → restart.** The background service is currently a
  plain console host, not a registered Windows service, so there is nothing for
  an updater to stop and restart yet. Replacing the *privileged, machine-wide*
  service binary under one UAC elevation arrives with the service installer.
  Until then the thin multi-user client refuses `update_apply`; only the
  embedded app self-updates.
- **The UI banner.** `vms://update-available` is emitted; wiring a "restart to
  install" banner to it and to the `update_apply` command is small frontend work
  still to do.

## Enabling it (one-time, maintainer)

The updater needs a Tauri **minisign** signing key pair — this is *not* a
code-signing certificate and is free:

1. Generate the key pair and keep the private key + its password secret:

   ```powershell
   npx tauri signer generate -w $HOME\.tauri\sentravue.key
   ```

   This writes the private key (`sentravue.key`) and the public key
   (`sentravue.key.pub`). **Back the private key up.** If it is lost, installed
   copies can no longer accept updates and every user must reinstall by hand.

2. Paste the **public** key's contents into `pubkey` in
   [`src-tauri/tauri.updater.conf.json`](../src-tauri/tauri.updater.conf.json)
   and commit it. The public key is not a secret.

3. Add the **private** key and its password as GitHub Actions repository
   secrets:
   - `TAURI_SIGNING_PRIVATE_KEY` — the contents of `sentravue.key`.
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` — the password you set.

   Until `TAURI_SIGNING_PRIVATE_KEY` is present, CI skips the updater path
   entirely (no overlay, no `.sig`, no manifest) and builds exactly as today.

## Releasing an update

1. Bump the version in `src-tauri/tauri.conf.json` **and** `src-tauri/Cargo.toml`
   and push a `vX.Y.Z` tag.
2. CI (`.github/workflows/windows-build.yml`) builds with the updater overlay,
   emits `Sentravue-Setup.exe` + `Sentravue-Setup.exe.sig`, generates
   `latest.json` (the signature embedded, the URL pointing at that tag's
   installer asset), and prepares a **draft** release with all three attached.
3. Test the build, then **publish** the draft. `releases/latest` ignores drafts,
   so the update only goes live to installed apps once you publish.

## First release with the updater

v1.4.0 has no updater, so the **first** updater-enabled release must be installed
by hand. Auto-update works only from that release onward (an installed copy
needs the `pubkey` and endpoint baked in to trust the next one).

[`tauri-plugin-updater`]: https://v2.tauri.app/plugin/updater/
