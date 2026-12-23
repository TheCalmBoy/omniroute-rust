#!/usr/bin/env python3
"""Fixture tests for tools/generate_sbom.py (stdlib unittest only).

Run: python3 tools/test_generate_sbom.py
"""

import importlib.util
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location(
    "generate_sbom", HERE / "generate_sbom.py"
)
sbom = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sbom)

CHECKSUM_A = "a" * 64
CHECKSUM_B = "b" * 64
CHECKSUM_C = "c" * 64

FIXTURE = f"""
version = 4

[[package]]
name = "dup"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{CHECKSUM_B}"

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "dup 1.0.0",
 "dup 2.0.0",
 "leaf",
]

[[package]]
name = "leaf"
version = "3.2.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{CHECKSUM_A}"
dependencies = [
 "dup 2.0.0 (registry+https://github.com/rust-lang/crates.io-index)",
]

[[package]]
name = "dup"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{CHECKSUM_C}"
"""


class GenerateSbomTest(unittest.TestCase):
    def build(self, text=FIXTURE, name="app", version="0.1.0"):
        return sbom.build_sbom(sbom.parse_lock(text), name, version)

    def test_components_sorted_with_checksums_and_purls(self):
        doc = self.build()
        self.assertEqual(doc["bomFormat"], "CycloneDX")
        self.assertEqual(doc["specVersion"], "1.5")
        self.assertEqual(doc["metadata"]["component"]["name"], "app")
        names = [(c["name"], c["version"]) for c in doc["components"]]
        self.assertEqual(
            names, [("dup", "1.0.0"), ("dup", "2.0.0"), ("leaf", "3.2.1")]
        )
        leaf = doc["components"][2]
        self.assertEqual(leaf["purl"], "pkg:cargo/leaf@3.2.1")
        self.assertEqual(
            leaf["hashes"], [{"alg": "SHA-256", "content": CHECKSUM_A}]
        )
        # No license data in a lockfile: none may be invented.
        for component in doc["components"]:
            self.assertNotIn("licenses", component)

    def test_dependency_graph_resolves_versioned_and_bare_names(self):
        doc = self.build()
        graph = {d["ref"]: d["dependsOn"] for d in doc["dependencies"]}
        self.assertEqual(
            graph["pkg:cargo/app@0.1.0"],
            [
                "pkg:cargo/dup@1.0.0",
                "pkg:cargo/dup@2.0.0",
                "pkg:cargo/leaf@3.2.1",
            ],
        )
        self.assertEqual(
            graph["pkg:cargo/leaf@3.2.1"], ["pkg:cargo/dup@2.0.0"]
        )
        self.assertEqual(graph["pkg:cargo/dup@1.0.0"], [])

    def test_deterministic_byte_identical_output(self):
        first = sbom.render(self.build())
        second = sbom.render(self.build())
        self.assertEqual(first, second)
        json.loads(first)

    def test_missing_root_fails_closed(self):
        with self.assertRaises(sbom.SbomError):
            self.build(name="nope")

    def test_bad_checksum_fails_closed(self):
        bad = FIXTURE.replace(CHECKSUM_A, "not-a-checksum")
        with self.assertRaises(sbom.SbomError):
            self.build(bad)

    def test_unresolved_dependency_fails_closed(self):
        bad = FIXTURE.replace('"leaf",', '"ghost",')
        with self.assertRaises(sbom.SbomError):
            self.build(bad)

    def test_empty_lock_fails_closed(self):
        with self.assertRaises(sbom.SbomError):
            sbom.parse_lock("version = 4\n")

    def test_cli_writes_file_and_rejects_bad_lock(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = pathlib.Path(tmp) / "Cargo.lock"
            lock.write_text(FIXTURE)
            recipe = pathlib.Path(tmp) / "PKGBUILD"
            recipe.write_text("depends=('glibc' 'gcc-libs')\n")
            out = pathlib.Path(tmp) / "sbom.cdx.json"
            ok = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "generate_sbom.py"),
                    "--lock",
                    str(lock),
                    "--name",
                    "app",
                    "--version",
                    "0.1.0",
                    "--pkgbuild",
                    str(recipe),
                    "--output",
                    str(out),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)
            self.assertEqual(json.loads(out.read_text())["bomFormat"], "CycloneDX")
            lock.write_text("version = 4\n")
            bad = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "generate_sbom.py"),
                    "--lock",
                    str(lock),
                    "--name",
                    "app",
                    "--version",
                    "0.1.0",
                    "--pkgbuild",
                    str(recipe),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(bad.returncode, 2)
            # Gateway SBOM without font/vendored contract fails closed.
            gateway = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "generate_sbom.py"),
                    "--lock",
                    str(lock),
                    "--name",
                    "omniroute-rust",
                    "--version",
                    "0.1.0",
                    "--pkgbuild",
                    str(recipe),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(gateway.returncode, 2)
            self.assertIn("--font-file", gateway.stderr)

    def test_scope_discloses_system_libs_and_root_purl(self):
        doc = sbom.build_sbom(
            sbom.parse_lock(FIXTURE),
            "app",
            "0.1.0",
            system_libs=["glibc", "gcc-libs"],
        )
        props = {p["name"]: p["value"] for p in doc["metadata"]["properties"]}
        self.assertIn(
            "pkgbuild-depends=glibc,gcc-libs",
            props["omniroute:system-libraries"],
        )
        self.assertIn("not-published-on-crates-io", props["omniroute:root-purl"])
        self.assertIn("not-included", props["omniroute:vendored-js"])
        self.assertIn("not-included", props["omniroute:embedded-font"])

    def test_pkgbuild_depends_are_the_system_lib_source(self):
        gui_recipe = """
pkgname=omniroute-rust-gui
depends=('webkit2gtk-4.1' 'gtk3' 'glib2' 'cairo'
         'gdk-pixbuf2' 'libayatana-appindicator' 'dbus' 'libsoup3'
         'gcc-libs' 'glibc' 'hicolor-icon-theme' "omniroute=$pkgver-$pkgrel")
makedepends=('rustup')
"""
        self.assertEqual(
            sbom.system_libraries(gui_recipe),
            [
                "webkit2gtk-4.1",
                "gtk3",
                "glib2",
                "cairo",
                "gdk-pixbuf2",
                "libayatana-appindicator",
                "dbus",
                "libsoup3",
                "gcc-libs",
                "glibc",
                "hicolor-icon-theme",
            ],
        )
        with self.assertRaises(sbom.SbomError):
            sbom.system_libraries("pkgname=x\nmakedepends=('rust')\n")

    def test_font_component_hash_pinned_no_invented_version(self):
        repo_font = (
            HERE.parent
            / "src/server/dashboard_assets/fonts/material-symbols-outlined.woff2"
        )
        component = sbom.font_component(repo_font)
        self.assertEqual(component["name"], "material-symbols-outlined")
        self.assertEqual(
            component["hashes"],
            [{"alg": "SHA-256", "content": sbom.FONT_SHA256}],
        )
        self.assertNotIn("version", component)
        doc = sbom.build_sbom(
            sbom.parse_lock(FIXTURE),
            "app",
            "0.1.0",
            font=component,
            system_libs=["glibc"],
        )
        root = [d for d in doc["dependencies"] if d["ref"].endswith("app@0.1.0")][0]
        self.assertIn(component["bom-ref"], root["dependsOn"])
        props = {p["name"]: p["value"] for p in doc["metadata"]["properties"]}
        self.assertIn("hash-pinned", props["omniroute:embedded-font"])
        with tempfile.TemporaryDirectory() as tmp:
            drifted = pathlib.Path(tmp) / "material-symbols-outlined.woff2"
            drifted.write_bytes(b"not the pinned subset")
            with self.assertRaises(sbom.SbomError):
                sbom.font_component(drifted)

    def test_vendored_components_hash_verified(self):
        import hashlib

        with tempfile.TemporaryDirectory() as tmp:
            base = pathlib.Path(tmp)
            lines = []
            for name in sbom.VENDORED:
                data = f"// {name}\n".encode()
                (base / name).write_bytes(data)
                lines.append(f"{hashlib.sha256(data).hexdigest()}  {name}")
            (base / "SHA256SUMS").write_text("\n".join(lines) + "\n")
            components = sbom.vendored_components(base)
            self.assertEqual(len(components), 4)
            by_name = {c["name"]: c for c in components}
            self.assertEqual(by_name["preact"]["version"], "11.3.0")
            self.assertEqual(by_name["htm"]["version"], "3.1.1")
            self.assertNotIn("version", by_name["preact-htm-binding"])
            self.assertEqual(
                by_name["preact"]["licenses"], [{"license": {"id": "MIT"}}]
            )
            self.assertEqual(
                by_name["htm"]["licenses"],
                [{"license": {"id": "Apache-2.0"}}],
            )
            doc = sbom.build_sbom(
                sbom.parse_lock(FIXTURE), "app", "0.1.0", vendored=components
            )
            root = [d for d in doc["dependencies"] if d["ref"].endswith("app@0.1.0")][0]
            self.assertIn("pkg:generic/preact@11.3.0", root["dependsOn"])
            # Drift fails closed.
            (base / "preact.mjs").write_bytes(b"tampered")
            with self.assertRaises(sbom.SbomError):
                sbom.vendored_components(base)


    def test_serial_hashes_full_content_not_just_refs(self):
        base = self.build()
        # Same refs, different checksum: serial must move.
        tampered = self.build(FIXTURE.replace(CHECKSUM_A, CHECKSUM_B))
        self.assertEqual(
            [c["bom-ref"] for c in base["components"]],
            [c["bom-ref"] for c in tampered["components"]],
        )
        self.assertNotEqual(base["serialNumber"], tampered["serialNumber"])
        # Same refs/checksums, different scope property: serial moves.
        scoped = sbom.build_sbom(
            sbom.parse_lock(FIXTURE), "app", "0.1.0", system_libs=["glibc"]
        )
        self.assertNotEqual(base["serialNumber"], scoped["serialNumber"])
        # Identical inputs: identical serial (deterministic).
        self.assertEqual(base["serialNumber"], self.build()["serialNumber"])

    def test_depends_parser_bash_semantics(self):
        # Later assignment replaces, += appends (bash order).
        self.assertEqual(
            sbom.parse_pkgbuild_depends(
                "depends=('glibc')\ndepends=('gcc-libs')\n"
                "depends+=('dbus')\n"
            ),
            ["gcc-libs", "dbus"],
        )
        # ')' inside quotes and comments do not end the array.
        self.assertEqual(
            sbom.parse_pkgbuild_depends(
                "depends=('glibc' # comment with ) paren\n"
                "         \"omniroute=$pkgver-$pkgrel\")\n"
            ),
            ["glibc", "omniroute=$pkgver-$pkgrel"],
        )
        self.assertEqual(
            sbom.parse_pkgbuild_depends(
                "# depends=('evil') is only a comment, don't count it\n"
                "depends=('glibc') # trailing depends=('evil')\n"
            ),
            ["glibc"],
        )
        for bad in (
            # Indented/function-local assignment makepkg would honor.
            "depends=('glibc')\npackage() {\n  depends=('dbus')\n}\n",
            # Command substitution / unquoted expansion.
            "depends=('glibc' $(evil))\n",
            'depends=("glibc" "$HOME")\n',
            "depends=(glibc; rm -rf /)\n",
            # Trailing shell syntax after the array.
            "depends=('glibc') && evil\n",
            # Duplicates and malformed tokens.
            "depends=('glibc' 'glibc')\n",
            "depends=('glibc' '-rf')\n",
            "depends=()\n",
            "depends=('glibc'\n",
            # Bypass spellings makepkg/bash would honor but a
            # line-anchored parser would miss.
            "depends=('glibc')\ndepends_x86_64=('dbus')\n",
            "depends=('glibc')\ndepends[1]='dbus'\n",
            "depends=('glibc')\ntrue; depends=('dbus')\n",
            "depends=('glibc')\nFOO=1 depends=('dbus')\n",
            "depends=('glibc')\ndeclare depends=('dbus')\n",
            "depends=('glibc')\nlocal depends\n",
            "depends=glibc\n",
            "depends=('glibc')\ndepends+=dbus\n",
            "depends=('glibc')\n{ depends=('dbus'); }\n",
            "depends=('glibc')\nif true; then depends=('dbus'); fi\n",
            "depends=('glibc')\neval \"depends=('dbus')\"\n",
            "depends=('glibc')\nsource ./extra.sh\n",
            "depends=('glibc')\n. ./extra.sh\n",
            "depends=('glibc')\nunset depends\n",
            "depends=('glibc')\nprintf -v depends %s dbus\n",
            "depends=('glibc')\ntrue; eval \"depends=('dbus')\"\n",
            "depends=('glibc')\nx=$(eval \"echo dbus\")\n",
            "depends=('glibc')\ntrue; . ./extra.sh\n",
        ):
            with self.assertRaises(sbom.SbomError, msg=bad):
                sbom.parse_pkgbuild_depends(bad)


if __name__ == "__main__":
    unittest.main()
