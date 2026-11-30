# Building Sentravue

Target: Windows 10/11 x64. The application is not built for other systems.

## Prerequisites

| Tool | Version | Install |
|---|---|---|
| Rust (stable, MSVC) | ≥ 1.96 | `winget install Rustlang.Rustup` |
| Visual Studio 2022 Build Tools | C++ workload + Windows 10/11 SDK | `winget install Microsoft.VisualStudio.2022.BuildTools` then add "Desktop development with C++" |
| Node.js | ≥ 20 (developed on 24 LTS) | `winget install OpenJS.NodeJS.LTS` |
| Python | ≥ 3.10 (only for `scripts/`) | `winget install Python.Python.3.12` |
| WebView2 Runtime | Evergreen | Included in Windows 11; installed by the installer on Windows 10 |

No FFmpeg, GStreamer or camera SDK is needed.

## Development build

```bash
npm ci
npm run tauri dev
```

This starts Vite on `http://localhost:1420` and the desktop window with
hot reload.

## Release build and installer

```bash
npm ci
npm run tauri build
```

Outputs:

- `src-tauri/target/release/Sentravue.exe` — the application.
- `src-tauri/target/release/bundle/nsis/Sentravue_<version>_x64-setup.exe` —
  the installer (rename to `Sentravue-Setup.exe` for distribution).

The first build downloads NSIS (the installer builder) through the Tauri
CLI. The installed application needs neither Rust nor Node.js.

A debug build with the UI embedded (used by the UI end-to-end test):

```bash
npx tauri build --debug --no-bundle
```

## Reproducibility

- Dependency versions are pinned exactly in `package.json`,
  `package-lock.json` and `src-tauri/Cargo.lock`. Use `npm ci` and keep
  `Cargo.lock` committed.
- CI builds from a clean checkout with `--locked`.
- Bit-for-bit identical binaries are **not** claimed or verified: Windows
  PE timestamps and the installer are not normalised.

## Code signing

Release binaries and the installer are currently unsigned. To sign, obtain
a code-signing certificate and configure `bundle.windows.signCommand` or
`certificateThumbprint` in `src-tauri/tauri.conf.json`. Never commit
certificates or keys.

## Regenerating generated files

```bash
python scripts/make_icon.py assets/icon-source.png && npx tauri icon assets/icon-source.png
python scripts/licenses.py     # THIRD_PARTY_LICENSES.md and SBOM.md
```

## Data locations

| Item | Location |
|---|---|
| Database, backups, logs (shared by all Windows accounts) | `%ProgramData%\Sentravue\` |
| Automatic sign-in secret (per Windows account) | `%LOCALAPPDATA%\io.github.adon27.sentravue\` |
| Data of CUL VMS, the former name (taken over automatically) | `%ProgramData%\CUL VMS\`, see `src-tauri/src/legacy.rs` |
| Override (portable use, tests) | environment variable `SENTRAVUE_DATA_DIR` |
| Log level | environment variable `SENTRAVUE_LOG` (e.g. `debug`) |
