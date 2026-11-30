"""Generates THIRD_PARTY_LICENSES.md and SBOM.md from the lock files.

Usage (from the repository root):

    python scripts/licenses.py           # write both files
    python scripts/licenses.py --check   # fail if a disallowed licence is present

Sources of truth:
- Rust: `cargo metadata` for src-tauri (resolved for x86_64-pc-windows-msvc,
  the only shipped target), excluding dev-only dependencies.
- JavaScript: package-lock.json, split into shipped (bundled into the UI)
  and build-time-only packages.

The licence policy is enforced on what is distributed. Build-only tools are
listed for transparency but are not part of the installer.
"""

import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-msvc"

# SPDX identifiers accepted for distributed components.
ALLOWED = {
    "MIT", "MIT-0", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "0BSD",
    "Unicode-3.0", "Unicode-DFS-2016", "CC0-1.0", "BSL-1.0", "MPL-2.0", "Unlicense",
    "CDLA-Permissive-2.0", "OpenSSL", "LLVM-exception", "Apache-2.0 WITH LLVM-exception",
}
# Font licences, accepted for font packages only (decided by the project
# owner on 2026-11-16 for the Roboto fonts of the Material 3 interface).
# The SIL Open Font License allows bundling fonts with software; it does not
# extend to code, so any other OFL component is still flagged for review.
FONT_ONLY = {"OFL-1.1"}
FONT_PACKAGE = re.compile(r"^@fontsource/")

# Weak copyleft accepted with obligations noted (file-level; unmodified use).
NOTED = {"MPL-2.0": "file-level copyleft: modifications to these files must be published; used unmodified"}
FORBIDDEN = re.compile(r"\b(AGPL|GPL|SSPL|BUSL|Commons-Clause)\b", re.I)


def cargo_metadata():
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET],
        cwd=ROOT / "src-tauri", capture_output=True, text=True, encoding="utf-8", check=True,
    ).stdout
    return json.loads(out)


def rust_packages():
    """Returns (shipped, build_only) lists of package dicts."""
    meta = cargo_metadata()
    by_id = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    root = meta["resolve"]["root"]

    def walk(start, kinds):
        seen, stack = set(), [start]
        while stack:
            cur = stack.pop()
            if cur in seen:
                continue
            seen.add(cur)
            for dep in nodes[cur]["deps"]:
                dep_kinds = {k["kind"] for k in dep["dep_kinds"]}  # None = normal
                if dep_kinds & kinds:
                    stack.append(dep["pkg"])
        return seen

    # Everything reachable through normal dependencies ends up in the binary.
    shipped_ids = walk(root, {None})
    # Build dependencies (and their trees) run at build time only.
    all_ids = set()
    stack = [root]
    while stack:
        cur = stack.pop()
        if cur in all_ids:
            continue
        all_ids.add(cur)
        for dep in nodes[cur]["deps"]:
            if {k["kind"] for k in dep["dep_kinds"]} & {None, "build"}:
                stack.append(dep["pkg"])
    shipped_ids.discard(root)
    build_ids = all_ids - shipped_ids - {root}

    def rows(ids):
        return sorted(
            ({"name": by_id[i]["name"], "version": by_id[i]["version"], "license": by_id[i].get("license") or "UNKNOWN",
              "source": by_id[i].get("repository") or ""} for i in ids),
            key=lambda r: (r["name"].lower(), r["version"]),
        )

    return rows(shipped_ids), rows(build_ids)


def npm_packages():
    lock = json.loads((ROOT / "package-lock.json").read_text(encoding="utf-8"))
    shipped, build = [], []
    for path, info in lock["packages"].items():
        if not path or info.get("link"):
            continue
        name = path.split("node_modules/")[-1]
        row = {"name": name, "version": info.get("version", ""), "license": info.get("license") or "UNKNOWN",
               "source": info.get("resolved", "")}
        (build if info.get("dev") or info.get("devOptional") else shipped).append(row)
    key = lambda r: (r["name"].lower(), r["version"])
    return sorted(shipped, key=key), sorted(build, key=key)


def spdx_terms(expr):
    return [t for t in re.split(r"\s+(?:OR|AND)\s+|[()/]", expr.replace(" WITH ", "-WITH-")) if t.strip()]


def acceptable(expr, name=""):
    """An expression is acceptable when at least one OR-alternative consists
    solely of allowed licences (font licences only for font packages)."""
    allowed = ALLOWED | FONT_ONLY if FONT_PACKAGE.match(name) else ALLOWED
    for alternative in re.split(r"\s+OR\s+|/", expr.strip("() ")):
        parts = [p.strip("() ") for p in re.split(r"\s+AND\s+", alternative)]
        if parts and all(p in allowed or p.replace("-WITH-", " WITH ") in allowed for p in parts):
            return True
    return False


def table(rows):
    lines = ["| Component | Version | Licence |", "|---|---|---|"]
    lines += [f"| {r['name']} | {r['version']} | {r['license']} |" for r in rows]
    return "\n".join(lines)


def summary(rows):
    counts = {}
    for r in rows:
        counts[r["license"]] = counts.get(r["license"], 0) + 1
    return "\n".join(f"- {lic}: {n}" for lic, n in sorted(counts.items(), key=lambda kv: (-kv[1], kv[0])))


def main():
    rust_shipped, rust_build = rust_packages()
    npm_shipped, npm_build = npm_packages()
    shipped = rust_shipped + npm_shipped

    problems = [r for r in shipped if not acceptable(r["license"], r["name"])]
    forbidden = [r for r in shipped if FORBIDDEN.search(r["license"]) and not acceptable(r["license"], r["name"])]
    if "--check" in sys.argv:
        for r in problems:
            print(f"licence needs review: {r['name']} {r['version']}: {r['license']}")
        sys.exit(1 if problems else 0)

    version = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))["version"]
    noted = [r for r in shipped if any(k in r["license"] and not acceptable(r["license"].replace(k, "")) for k in NOTED)]

    third = f"""# Third-party licences

Sentravue {version} is licensed under the Apache License 2.0. It includes the
third-party components listed below. This file is generated by
`scripts/licenses.py` from `src-tauri/Cargo.lock` and `package-lock.json`;
do not edit it by hand.

Licence texts for each component are available from its source repository
and from the crates.io / npm package. Where a component offers a choice of
licences (for example `MIT OR Apache-2.0`), Sentravue uses it under the
Apache-2.0 or MIT alternative.

## Not included

- **No FFmpeg, GStreamer, x264/x265 or other codec libraries** are bundled.
  Video is decoded by the codecs of the Windows installation (through
  WebView2). H.265 decoding therefore depends on the HEVC support present
  on the computer.
- **No Dahua or Hikvision SDK** files are included or used.
- **Microsoft Edge WebView2 Runtime** is a separate Microsoft component. The
  installer contains Microsoft's bootstrapper, which downloads the runtime
  from Microsoft if it is missing; it is covered by Microsoft's own terms.

## Modified components

- **retina 0.4.22** (MIT OR Apache-2.0) is included as a copy in
  `src-tauri/vendor/retina` with small additions: the RTSP `Scale` and
  `Rate-Control` headers for recorder playback and export, Digest-only
  authentication, and H.265 fixes. The changes are described in
  `src-tauri/vendor/retina/SENTRAVUE-PATCH.md`.

## Fonts

- The Roboto and Roboto Mono fonts (`@fontsource/*`) are licensed under the
  SIL Open Font License 1.1, which allows bundling them with software. The
  policy accepts OFL-1.1 for font packages only.

## Policy result

- Distributed components: {len(shipped)} ({len(rust_shipped)} Rust crates, {len(npm_shipped)} npm packages)
- Components needing licence review: {len(problems)}
- GPL / AGPL / source-available components: {len(forbidden)}

{"All distributed components are under permissive licences accepted by the project policy." if not problems else "Components needing review:\n\n" + table(problems)}

{("### Weak-copyleft components\n\n" + "\n".join(f"- {r['name']} {r['version']} ({r['license']}): {NOTED['MPL-2.0']}" for r in noted) + "\n") if noted else ""}
## Licence summary (distributed components)

{summary(shipped)}

## Rust crates compiled into the application

{table(rust_shipped)}

## JavaScript packages bundled into the user interface

{table(npm_shipped)}
"""
    (ROOT / "THIRD_PARTY_LICENSES.md").write_text(third, encoding="utf-8", newline="\n")

    sbom = f"""# Software Bill of Materials

Product: Sentravue {version}
Supplier: ADON DOMINIC
Generated by `scripts/licenses.py` from the lock files; do not edit by hand.
Target: Windows 10/11 x64 ({TARGET}).

## Runtime components (distributed in the installer)

### Rust crates ({len(rust_shipped)})

{table(rust_shipped)}

### JavaScript packages ({len(npm_shipped)})

{table(npm_shipped)}

### External runtime

| Component | Supplier | Notes |
|---|---|---|
| Microsoft Edge WebView2 Runtime | Microsoft | Evergreen runtime; installed by Microsoft's bootstrapper if missing |
| Windows media codecs (H.264; H.265 where present) | Microsoft / GPU vendor | Used through WebView2; not redistributed |

## Build-time only (not distributed)

### Rust build dependencies ({len(rust_build)})

{table(rust_build)}

### JavaScript build tools ({len(npm_build)})

{table(npm_build)}
"""
    (ROOT / "SBOM.md").write_text(sbom, encoding="utf-8", newline="\n")
    print(f"distributed: {len(rust_shipped)} crates + {len(npm_shipped)} npm; build-only: {len(rust_build)} crates + {len(npm_build)} npm")
    print(f"needing review: {len(problems)}; forbidden: {len(forbidden)}")
    for r in problems:
        print(f"  REVIEW {r['name']} {r['version']}: {r['license']}")


if __name__ == "__main__":
    main()
