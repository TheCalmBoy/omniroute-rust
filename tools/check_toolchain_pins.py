#!/usr/bin/env python3
"""Toolchain drift gate: one Rust version, named in four places.

rust-toolchain.toml is the source of truth for local builds; CI
(ci.yml env, tauri-gui.yml), and the Containerfile must name the
same version. Bumping one alone fails here instead of silently
building releases with a different compiler than tests ran.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def grab(path, pattern, label):
    text = (ROOT / path).read_text(encoding="utf-8")
    match = re.search(pattern, text)
    if not match:
        print(f"check_toolchain_pins: no {label} pin found in {path}", file=sys.stderr)
        sys.exit(2)
    return match.group(1)


def main():
    pins = {
        "rust-toolchain.toml": grab(
            "rust-toolchain.toml", r'channel\s*=\s*"([^"]+)"', "channel"
        ),
        ".github/workflows/ci.yml": grab(
            ".github/workflows/ci.yml", r'RUST_TOOLCHAIN:\s*"([^"]+)"', "RUST_TOOLCHAIN"
        ),
        ".github/workflows/tauri-gui.yml": grab(
            ".github/workflows/tauri-gui.yml",
            r"toolchain:\s*([0-9][^\s]*)",
            "toolchain",
        ),
        "Containerfile": grab(
            "Containerfile", r"rust:([0-9][^-]*)-slim", "rust base image"
        ),
    }
    versions = set(pins.values())
    if len(versions) != 1:
        for path, version in sorted(pins.items()):
            print(f"  {path}: {version}", file=sys.stderr)
        print(
            "check_toolchain_pins: toolchain pins drifted; bump every pin together",
            file=sys.stderr,
        )
        return 1
    print(f"toolchain pins agree: {versions.pop()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
