## What this changes

<!-- One or two sentences. Link the issue if there is one. -->

## How it was tested

<!-- Commands run and, for device work, the make / model / firmware tested.
     Say plainly if something could not be tested. -->

## Checklist

- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass
- [ ] `npm run typecheck` and `npm test` pass
- [ ] New behaviour and bug fixes have tests; no test was disabled or weakened
- [ ] New backend commands check a permission and audit state changes
- [ ] No credentials, device addresses, footage or databases are included
- [ ] Documentation and `CHANGELOG.md` are updated
- [ ] If dependencies changed: `python scripts/licenses.py` was run and the result committed
