#!/usr/bin/env python3
"""Toolchain drift gate: one Rust version, named in five places.

rust-toolchain.toml is the source of truth for local builds; CI
(ci.yml env, tauri-gui.yml), the Containerfile, and the GUI
PKGBUILD's rustup pin must name the same version. (The Arch GUI
build script reads rust-toolchain.toml directly.) Bumping one
alone fails here instead of silently building releases with a
different compiler than tests ran.

Every match in every file is checked, not the first: bash and
YAML both let a later assignment override an earlier one, so a
second differing pin appended below the checked one would
otherwise be the one that actually builds.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

PATTERNS = {
    "rust-toolchain.toml": r'channel\s*=\s*"([^"]+)"',
    ".github/workflows/ci.yml": r'RUST_TOOLCHAIN:\s*"([^"]+)"',
    ".github/workflows/tauri-gui.yml": r"toolchain:\s*\"?([0-9][^\s\"]*)",
    "Containerfile": r"rust:([0-9][^-]*)-slim",
    "packaging/arch/gui/PKGBUILD": r"_rust_toolchain=\"?([0-9][^\s\"]*)",
}


def pins_from_texts(texts):
    """{path: [every pinned version in that file]}."""
    return {
        path: re.findall(PATTERNS[path], texts[path]) for path in PATTERNS
    }


def check(texts):
    """Return (errors, agreed_version_or_None)."""
    errors = []
    pins = pins_from_texts(texts)
    versions = set()
    for path, found in pins.items():
        if not found:
            errors.append(f"no toolchain pin found in {path}")
        versions.update(found)
    if len(versions) > 1:
        for path, found in sorted(pins.items()):
            errors.append(f"  {path}: {found}")
        errors.append(
            "toolchain pins drifted; bump every pin together "
            "(every occurrence, not just the first)"
        )
    return errors, (versions.pop() if len(versions) == 1 else None)


def main():
    texts = {
        path: (ROOT / path).read_text(encoding="utf-8") for path in PATTERNS
    }
    errors, version = check(texts)
    if errors:
        for error in errors:
            print(f"check_toolchain_pins: {error}", file=sys.stderr)
        return 1
    print(f"toolchain pins agree: {version}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
