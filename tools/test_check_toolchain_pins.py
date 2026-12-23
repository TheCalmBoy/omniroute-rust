#!/usr/bin/env python3
"""Fixture tests for tools/check_toolchain_pins.py.

Run: python3 tools/test_check_toolchain_pins.py
"""

import importlib.util
import pathlib
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location(
    "check_toolchain_pins", HERE / "check_toolchain_pins.py"
)
pins = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pins)

GOOD = {
    "rust-toolchain.toml": 'channel = "1.100.1"\n',
    ".github/workflows/ci.yml": 'RUST_TOOLCHAIN: "1.100.1"\n',
    ".github/workflows/tauri-gui.yml": "toolchain: 1.100.1\n",
    "Containerfile": "FROM rust:1.100.1-slim-bookworm\n",
    "packaging/arch/gui/PKGBUILD": "_rust_toolchain=1.100.1\n",
}


class CheckToolchainPinsTest(unittest.TestCase):
    def test_agreeing_pins_pass(self):
        errors, version = pins.check(GOOD)
        self.assertEqual(errors, [])
        self.assertEqual(version, "1.100.1")

    def test_second_differing_pin_fails(self):
        # Bash/YAML last assignment wins: a differing pin appended
        # after the checked one must not slip past first-match.
        for path, extra in (
            ("packaging/arch/gui/PKGBUILD", "_rust_toolchain=1.99.0\n"),
            (".github/workflows/ci.yml", 'RUST_TOOLCHAIN: "1.99.0"\n'),
            (".github/workflows/tauri-gui.yml", "toolchain: 1.99.0\n"),
            ("Containerfile", "FROM rust:1.99.0-slim-bookworm\n"),
            ("rust-toolchain.toml", 'channel = "1.99.0"\n'),
        ):
            texts = dict(GOOD)
            texts[path] = GOOD[path] + extra
            errors, _ = pins.check(texts)
            self.assertTrue(errors, path)

    def test_missing_pin_fails(self):
        texts = dict(GOOD)
        texts["Containerfile"] = "FROM debian:bookworm-slim\n"
        errors, _ = pins.check(texts)
        self.assertTrue(any("Containerfile" in e for e in errors), errors)


if __name__ == "__main__":
    unittest.main()
