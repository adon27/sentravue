# Multi-user architecture: background service + thin per-user clients

**Status:** proposal / plan · **Target:** let any Windows account on a computer use
Sentravue at the same time (SmartPSS-style), without two engines fighting over one
database.

## 1. The problem

Today Sentravue is **one process** that is both the engine and the UI
(`lib.rs` → `Core::start`, `app.rs:488`). Consequences the user hit:

- **"Incompatible database."** The app refuses a database whose schema is newer
  than the build opening it (`db.rs check_schema` → `IncompatibleDatabase`). It
  surfaces per-user because every account opens the *same* shared database file.
- **One user at a time.** A cross-session file lock on the shared data folder
  (`app::lock_data_dir`, `app.rs:133`) allows only one engine per machine; a
  second Windows session gets *"Sentravue is already running on this computer."*
- **Per-user access gate.** The shared folder `%ProgramData%\Sentravue` is
  ACL-restricted to the local group **Sentravue Operators** (`installer-hooks.nsh`,
  `app.rs:197`). Any account not in the group is denied — reproduced live: as
  `AD` (non-elevated) we get *"Access to C:\ProgramData\Sentravue is denied."*

SmartPSS behaves differently because it is a **per-user client** — each account
has its own independent store, so several can run at once. They are independent
viewers, not a shared single-writer recording engine.

The engine *must* stay single-writer: on start `recorder.recover()` marks **all**
open recordings interrupted (`app.rs:552`), and retention, schedules and backups
all write the shared DB with no cross-process coordination (`app.rs:578-617`).
Two engines would corrupt each other — which is exactly why the file lock exists
(`app.rs:124-132`).

**Goal:** keep one engine/one database, but let many users view and operate it
concurrently. The answer is the standard VMS shape: a **background service** that
owns the engine, and **thin per-user clients** that connect to it.

## 2. Current architecture (as-is)

```
┌──────────────────────── one Sentravue.exe (per signed-in user) ─────────────────────┐
│  WebView2 UI ──Tauri invoke──▶  commands::handler() ──▶ api::* (session+permit gate) │
│      ▲  │                                   │                                         │
│      │  └── ws://127.0.0.1:{port}/stream ───┼──▶ media server (loopback WS, tickets)  │
│      └────── vms://event / vms://status ◀───┤                                         │
│                                        Core │ (db, sessions[in-mem], streams,         │
│                                             │  recorder, supervisor, retention, …)    │
│                                  holds the data-folder LOCK  → single engine/machine  │
└──────────────────────────────────────────────────────────────────────────────────────┘
          data: %ProgramData%\Sentravue  (ACL: "Sentravue Operators" group)
```

Key seams that make the split cheap (from the architecture map):

- **~100 token-gated commands** are the entire control plane
  (`commands.rs:683`, each forwards to `api::*` through the `session()` + `permit()`
  gate in `api/mod.rs:39-84`). **That command set is already the service API** —
  permission-checked and windowless-testable.
- The **frontend already speaks a thin RPC**: `src/services/api.ts` has a single
  `call<T>()` (`api.ts:41`) that injects the session `token` into every call. Swap
  what `call` talks to, and the UI is unchanged.
- The **media plane already crosses a socket**: a loopback WebSocket media server
  (`stream/server.rs`, 127.0.0.1:ephemeral) with single-use **tickets** (TTL 30 s,
  bound to the issuing session, `manager.rs:301`) and a non-loopback-peer drop
  (`server.rs:75`), re-validating the session every 2 s. Many viewers already
  share one upstream per `StreamKey` (`manager.rs:66`).
- **Sessions are in-memory in `Core`** (`security/session.rs:93`) — a service
  owns them; clients hold only a token.
- **Push** is `vms://event` / `vms://status` from `Core` broadcast channels
  (`lib.rs:35,52`) — becomes a service→client notification stream.

## 3. Target architecture

```
┌── Sentravue Service (LocalSystem, auto-start, 1 per machine) ───────────────┐
│  Core (db, sessions, streams, recorder, supervisor, retention, backups…)    │
│  holds the data-folder LOCK  →  the ONLY engine, the ONLY DB writer         │
│   ├── control RPC: \\.\pipe\sentravue   (named pipe, DACL: interactive users)│
│   └── media: ws://127.0.0.1:{port}/stream?ticket=…  (existing loopback WS)   │
└──────▲───────────────────────────▲──────────────────────────────▲──────────┘
       │ pipe (commands+push)       │ pipe                          │ media ws
┌──────┴─────────┐          ┌───────┴────────┐             (each webview connects
│ Client (user A)│          │ Client (user B)│              directly, loopback)
│ WebView2 UI    │          │ WebView2 UI    │
│  ▲ Tauri invoke│          │  ▲ Tauri invoke│   ← api.ts UNCHANGED
│  └─ Rust shim ─┘          │  └─ Rust shim ─┘   ← shim forwards to the service
└────────────────┘          └────────────────┘
   runs in ANY account, needs NO folder access, NO data lock
```

**Sentravue Service** (`sentravue-service.exe`, new bin): runs `Core::start`, all
background loops, the DB lock, the media WS, and a **control RPC endpoint**. It is
the single engine. Runs as **LocalSystem**, auto-starts at boot, independent of
any user session, and restarts via the Service Control Manager.

**Sentravue Client** (the existing Tauri app, now thin): WebView2 UI + a small
Rust **proxy shim**. The webview keeps talking to its own Rust over Tauri invoke
(`api.ts` essentially unchanged); the shim forwards each command to the service
over the pipe, relays the push stream back as `vms://event`/`vms://status`, and
points the media WebSocket at the service's media port. The client **touches no
database and takes no lock**, so multiple clients in multiple accounts run at once.

### Why this matches the codebase

- The single-writer invariant is **preserved, not weakened**: exactly one engine
  (the service) owns the DB and the lock. Clients are viewers — the same model the
  media server already uses (many viewers, one upstream per `StreamKey`).
- `Core` is already decoupled from the Tauri shell (it runs windowless in tests),
  so hosting it in a service is a lift, not a rewrite.
- The command gate (`session()`+`permit()`) is transport-agnostic — it needs a
  token and a `Core`, not a Tauri `State`.

## 4. The control-plane transport

Two planes, mirroring today:

- **Control plane (the ~100 commands):** a **named pipe** `\\.\pipe\sentravue`
  with a DACL granting the interactive-users group + the service account.
  - Chosen over a loopback TCP port because a pipe is **OS-enforced local-only**
    and its **DACL authenticates at the Windows level** — no listening TCP control
    port that any local process can probe or brute-force `login` against.
  - The webview cannot open a pipe directly, which is fine: the webview talks to
    the **client's Rust shim** over Tauri invoke (unchanged), and the *shim* owns
    the pipe. One framed request/response per command, JSON payloads identical to
    today's `{ token, ...args }`.
  - Message framing: length-prefixed JSON `{ id, command, args }` →
    `{ id, ok|err, data }`. A second pipe instance (or a `subscribe` message)
    carries the push stream (`vms://event`, `vms://status`, `vms://close-requested`).
- **Media plane:** unchanged. The webview opens
  `ws://127.0.0.1:{media_port}/stream?ticket=…` straight to the **service's** media
  server. Loopback is shared by all Windows sessions, the ticket is issued by the
  service on `open_stream` (forwarded through the shim), and the existing
  non-loopback drop + 2 s session re-validation still apply. The client learns the
  port from a command (e.g. extend `app_status`/a new `media_endpoint`).

**Alternative considered:** loopback HTTP/WS for the control plane too (reuses the
WS stack, lets the webview call the service directly and shrink the shim). Rejected
as the default because a loopback TCP control port is reachable by every local user
and must then defend `login` itself; the pipe avoids that. Keep it as a fallback if
a pipe proves awkward (e.g. non-Windows dev).

## 5. Identity, auth and access control

- **Authorization stays Sentravue users/roles/permissions** — already built
  (`security/session.rs`, `api/mod.rs`). Clients `login` over the pipe and hold a
  token; the **service owns the in-memory session table**. Idle-lock, unlock,
  per-channel scope and the admin bypass all keep working unchanged.
- **Windows-level gate:** the pipe DACL decides *which Windows accounts may reach
  the service at all* (interactive users). Sentravue login then decides *what they
  can do*. Optionally map a Windows account → a Sentravue user for silent sign-in
  (auto-login already exists, per-account DPAPI secret in `user_dir`,
  `auth.rs:81`); the client presents that secret to the service on connect.
- **The Operators-group folder gate disappears for users.** Clients never open
  `%ProgramData%\Sentravue`; only the service (LocalSystem) does. This removes the
  per-user "access denied" entirely — **any** account can run the client. The
  folder ACL can be tightened to SYSTEM/Administrators only (the group becomes
  optional/legacy).
- **Secrets.** Recorder passwords are DPAPI **machine scope** today, so the
  LocalSystem service decrypts them fine. The per-user `autologin.bin` stays
  per-account. Password-reset elevation (`password_reset::launch_elevated`,
  `auth.rs:273`) becomes **unnecessary** — the service already runs elevated, so a
  reset is just a service operation.

## 6. Install, service lifecycle and migration

- **Installer** registers `sentravue-service` as a Windows service: **auto-start,
  LocalSystem, SCM failure-restart** (replaces today's per-user Run-key autostart
  of the engine, `platform::set_start_with_windows`). It still installs the client
  per machine; the client may optionally auto-start **per user** (Start Menu +
  opt-in Run key — client only, no engine).
- **Service owns the folder:** the installer's ACL/group dance in
  `installer-hooks.nsh` simplifies to "create the folder, grant SYSTEM/Admins";
  the Operators-group steps can be dropped once clients no longer touch the folder.
- **Upgrade:** stop the service → replace binaries → start the service, which runs
  the **one** DB migration with its automatic `pre-migration-*.db` backup
  (`db.rs open`). Because only the service migrates, the per-user
  "incompatible database" race cannot happen in normal use; the only remaining
  guard is installing an *older* service over a newer DB, handled as today.
- **Single-instance semantics:** the data-folder **lock moves to the service only**
  (still one engine/machine). The client drops the cross-session file lock
  entirely; within a single user session it keeps "focus the existing window"
  (`tauri_plugin_single_instance`), but **different accounts each get their own
  client**.
- **Uninstall:** stop + remove the service; keep the data folder (DB, recordings
  index, backups), as today.

## 7. Keeping single-process mode (dev, test, portable)

Keep an **Embedded** backend: the client runs `Core` in-process (today's model)
when no service is present. Used for `cargo test` (windowless `Core` already),
`tauri dev`, and the portable `SENTRAVUE_DATA_DIR` mode. Selected by a build
feature or runtime probe (is the service pipe present?). This means Phase 1 ships
with **zero behavior change** and every later phase has a working fallback.

## 8. Phased delivery (each phase independently shippable)

- **Phase 1 — Backend seam (no behavior change).** Have the command layer hold the
  engine as a `Backend` enum instead of a bare `Arc<Core>`. The one variant today,
  `Embedded`, is the in-process engine (`api::*` called directly, as now), so there
  is a single managed type to extend when the remote variant lands in Phase 3.
  `api.ts` untouched. Ship with `Embedded`. *Risk: low.*
- **Phase 2a — Service host + control RPC (done).** New `sentravue-service` bin:
  `Core::start` + all background loops + the existing media WS, no UI, plus the
  control RPC over the `\\.\pipe\sentravue` named pipe (length-prefixed JSON, a
  per-connection writer, an 8 MiB request cap). A dispatch layer maps a first
  slice of commands to `api::*` by their Tauri names and `invoke` arg keys;
  integration tests drive the protocol over a real pipe (two concurrent clients,
  bad input, oversized frame). Requires `SENTRAVUE_DATA_DIR`; remember-me and
  auto-login stay client-side. *Risk: med.*
- **Phase 2b — Full command coverage (done).** All 111 registered commands are
  accounted for: 105 run engine-side through the dispatcher, and six are listed
  as client-side (`confirm_close`, `auto_login`, `open_folder`,
  `reveal_device_export`, `decoder_capability`, `request_password_reset`) and
  refused with a distinct message so a client knows to run them itself. The
  frame protocol now tags each response with a `kind` byte (JSON or, for
  `read_recording`, a binary `u64` id + raw bytes), caps response size, and caps
  in-flight requests per connection with a semaphore. A completeness test parses
  the real `generate_handler!` list so no new command can be forgotten; state
  tests cover the camelCase `groupId`/`id` arguments. *Risk: low-med.*
  - *Client requirements it sets up:* a Phase 3 client must **read responses
    while it sends** (responses can arrive out of order, and at the in-flight cap
    the service stops reading), and handle the two response kinds. `auto_login`
    and remember-me are refused as client-side, but the client cannot complete
    them alone — it can decrypt its local secret, yet validating it and minting a
    session need the engine's database and session store, so Phase 3 adds an
    engine-side "redeem secret" method (and a matching "enable remember-me").
  - *Deferred to later phases (Phase 4 blockers):*
    - `export_device_clip` takes a caller-chosen absolute `.mp4` save path
      (`ExportRequest.path`, validated by `chosen_path`). Engine-side that means
      the **service (LocalSystem) writes where the caller names** — a user with
      only export permission could have SYSTEM write to a path they choose.
      Before the service is installed, impersonate the pipe client for the write,
      or export to the shared folder and let the client copy the file out.
    - `request_password_reset` shows a UAC prompt and its elevated helper opens
      the database directly — reconcile with the service holding the data-lock.
    - `stage_restore` stays engine-side, but a staged restore then applies on the
      **service's** next start, not the app's.
    - `save_snapshot` carries a base64 image and so is bounded by the 8 MiB
      request cap.
    - **Pipe ownership before a password.** Any local process can try to create
      the `\\.\pipe\sentravue` name; first to create it wins. Before a client
      sends credentials over the pipe it must verify the server end is owned by
      the service account (LocalSystem), e.g. via `GetNamedPipeServerProcessId` +
      the process owner, or the pipe's SID. Opt-in remote mode in Phase 3 defers
      this; Phase 4 (service install) must enforce it before remote is a default.
    - **Update path + version skew.** There is no auto-updater today: updates are
      manual (run the newer installer). The app is a single binary that picks its
      mode at launch, so an update replaces one `.exe` + the webview assets. The
      service split adds three constraints: (1) the service is machine-wide and
      runs as LocalSystem, so an update is an elevated (UAC) action — but one
      update then covers every user at once; (2) the running service holds a file
      lock on its own `.exe`, so the update must stop the service, swap the binary,
      and restart it (clients then reconnect — `RemoteClient` already reconnects on
      a dropped pipe); (3) **version skew** is the real risk — after an update an
      old client may talk to a new service (or vice versa) and any change to the
      `wire` frame format would silently corrupt a frame. Mitigation: reserve a
      `wire::PROTOCOL_VERSION`, have the client send it on `subscribe`/first call,
      and reject a mismatch with a clear "relaunch the client" error instead of
      decoding a bad frame. When an auto-updater is added later, it must drive the
      **installer** (elevated, replacing the privileged service binary), not just
      hot-swap the webview — e.g. `tauri-plugin-updater` checking GitHub Releases,
      with a **check → download in the background → apply on next restart** flow so
      a live-view session is never interrupted mid-stream.
- **Phase 3a — Remote client transport (done).** A shared `wire` module holds the
  framing and the request/response types for both ends. `RemoteClient` is the
  thin client's end of the pipe: one background reader task owns the read half
  and resolves each call through a oneshot keyed by request id, so calls may
  complete out of order while the client keeps sending. A dropped connection
  fails every in-flight call and the **next** call reconnects — a command already
  written is never resent, so a side-effecting command cannot run twice. Oversized
  requests are rejected locally (the server would otherwise close the connection),
  and the service's error is passed through untouched as `{ code, message }`.
  **Push** rides the same connection: a `subscribe { token }` request starts a
  per-connection task that forwards `vms://event` / `vms://status` as kind-2
  frames, **filtered by the subscriber's permissions and channel scope** (the pipe
  is reachable by other Windows accounts, so it must not leak events or camera
  status) and **ended when the session ends** (re-checked passively, so it never
  postpones the idle lock). Channel-scoped users are not sent device-level status
  at all, since it carries no channel to filter on. Tested headless against the
  real server: concurrency past the in-flight cap, a binary read, drop-and-
  reconnect, and push (refused without a live session, delivered to a subscriber,
  stopped after logout), plus a unit matrix over the permission/scope filter.
  *Risk: med.*
- **Phase 3b — Remote client GUI wiring.** Start the client in remote mode
  (`SENTRAVUE_BACKEND=remote`, explicit opt-in — **never** fall back to embedded,
  which would start a second engine; remote mode takes no data lock and ignores
  `SENTRAVUE_DATA_DIR`). Wrap the `generate_handler!` closure: forward to the
  service when a `RemoteClient` is managed, otherwise run the embedded handler
  unchanged. Handle the six client-side commands locally (`open_folder` /
  `reveal_device_export` fetch the path over the pipe then open Explorer;
  `decoder_capability` checks the session then runs the codec check locally;
  `auto_login` returns null for now; `request_password_reset` refuses with a clear
  message; `confirm_close` keeps its local handler). Relay `RemoteClient` push to
  the webview as `vms://event` / `vms://status`, subscribing on each new token and
  after a reconnect. Point the media WS at the service's port (first check whether
  `StreamTicket` / `PlaybackTicket` already carry it). Prove one client end-to-end.
  *Risk: med.*
- **Phase 4 — Auto-update + service install + concurrency.**
  - *Done:* the `wire::PROTOCOL_VERSION` handshake (the first frame on every
    control-pipe connection; a mismatch is rejected with a clear "relaunch"
    error instead of misreading a changed frame). Bump it on any incompatible
    wire/command change.
  - *Scaffolded (disabled until a signing key is configured):* the embedded-app
    auto-updater (`api::update` + `tauri-plugin-updater`) — check on launch +
    daily, background download, apply on a user-initiated restart after an
    orderly engine shutdown. See `docs/auto-update.md`.
  - *Still to do:* installer registers the service; drop the client's
    folder-access + data-lock; allow simultaneous multi-user clients; migrate
    existing installs (service takes over the folder); validate
    fast-user-switching and RDP (two accounts, one engine, live video in both).
    The service is still a plain console host (not an SCM service), so the
    updater's stop→replace→restart of the *privileged* binary, and the
    `vms://update-available` UI banner, land here too.
  *Risk: med-high (install + Windows session edges).*
- **Phase 5 — Hardening.** Service recovery/upgrade/rollback, pipe-DACL + token
  auth review, `login` rate-limit over the transport, load tests (many concurrent
  viewers across sessions), session-persistence decision (a service restart
  currently drops in-memory sessions → clients re-login; persist if undesirable).

## 9. Risks and open decisions

- **Local transport auth** — recommend named pipe + DACL over loopback TCP; decide
  per-request token vs per-connection handshake.
- **Brute-force on `login`** over the local transport — keep account lockout; add
  a connection-level rate limit.
- **Service restart drops sessions** (in-memory) — acceptable (re-login) or persist
  a session table; decide in Phase 5.
- **Decode stays client-side** — the H.265 hardware check (`codec_check`,
  confirmed `hevc_hardware=true` on this machine's GTX 1630) runs **per client**,
  since WebCodecs decodes in each webview; the service only relays compressed NALs.
  No change needed.
- **Tray/notifications/"start with Windows"** become **client** concerns; the
  "start with Windows" setting splits into "service auto-start" (machine) and
  "open the client at sign-in" (per user).
- **WebView2 per user** — each client needs the runtime; the installer already
  bundles it (`webviewInstallMode: offlineInstaller`).

## 10. What does *not* change

The ~100 commands and their payloads, the permission model, the stream wire format
and ticket flow, the database schema, and the UI. This is a **transport and
hosting** change around a `Core` that already assumes single ownership — not a
rewrite of the engine or the frontend.
