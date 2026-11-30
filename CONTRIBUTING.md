# Contributing to Sentravue

Thank you for helping. Sentravue is maintained by ADON DOMINIC.

## Ground rules

- Be respectful; see [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
- Report security problems privately; see [SECURITY.md](SECURITY.md).
- Never include real camera addresses, credentials, recordings, databases
  or network diagrams in issues, tests, screenshots or commits.
- Contributions are licensed under the Apache License 2.0. By opening a
  pull request you confirm you have the right to contribute the code under
  that licence.

## Getting started

Set up the toolchain as described in [BUILD.md](BUILD.md). The Rust engine
is in `src-tauri/src`, the React interface in `src`, and the camera simulator
used by the tests in `tests/camsim`.

## Before you open a pull request

All of these must pass; CI runs the same commands:

```bash
cd src-tauri
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cd ..
npm run typecheck
npm test
python scripts/licenses.py --check
```

Also:

- Add tests for new behaviour and for every bug fix. Do not disable or
  weaken a test to get a build through.
- Every new backend command must resolve the session, check a permission,
  and audit state changes (see `src-tauri/src/api/mod.rs`).
- Update the documentation and `CHANGELOG.md` in the same pull request.
- If you add a dependency, run `python scripts/licenses.py` and commit the
  regenerated `THIRD_PARTY_LICENSES.md` and `SBOM.md`. GPL, AGPL and
  source-available licences are not accepted.

## Adding a device integration

Integrations live under `src-tauri/src/devices/` and must not be referenced
from `src-tauri/src/stream/`. Do not commit manufacturer SDK binaries or
headers. Record what you tested, on which model and firmware, in
[docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) — only list a device as
validated if you tested that function on that hardware.

## Reporting bugs

Include the Sentravue version, Windows version, device make/model/firmware
(no addresses or passwords), what you expected, what happened, and the
relevant lines from the log folder shown in Settings → Diagnostics.
