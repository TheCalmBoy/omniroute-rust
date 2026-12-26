#!/usr/bin/env python3
"""Fixture tests for verify_package_pair + verify_sbom_content.

Run: python3 tools/test_verify_package_pair.py
These run in the supply_chain PR job: the pair/SBOM gates must
have tests before a tag ever reaches the publish gate.
"""

import importlib.util
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent


def load(name):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


sbom = load("generate_sbom")
pair = load("verify_package_pair")
content = load("verify_sbom_content")

VERSION = "1.2.3"
PKGREL = "31"
GW_RECIPE = "depends=('gcc-libs' 'glibc')\n"
GUI_RECIPE = (
    "depends=('webkit2gtk-4.1' 'gtk3' 'glib2' 'cairo'\n"
    "         'gdk-pixbuf2' 'libayatana-appindicator' 'dbus' 'libsoup3'\n"
    "         'gcc-libs' 'glibc' 'hicolor-icon-theme' "
    '"omniroute=$pkgver-$pkgrel")\n'
)
GUI_DEPENDS = sbom.system_libraries(GUI_RECIPE)


def lock_text_for(root):
    return f"""
version = 4
[[package]]
name = "{root}"
version = "{VERSION}"
dependencies = ["leaf"]
[[package]]
name = "leaf"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{'a' * 64}"
"""


def lock_for(root):
    return sbom.parse_lock(lock_text_for(root))


def gateway_sbom():
    vendored = sbom.vendored_components(
        ROOT / "src/server/dashboard_assets/vendor"
    )
    font = sbom.font_component(
        ROOT
        / "src/server/dashboard_assets/fonts/material-symbols-outlined.woff2"
    )
    return sbom.build_sbom(
        lock_for("omniroute-rust"),
        "omniroute-rust",
        VERSION,
        vendored=vendored,
        font=font,
        system_libs=sbom.system_libraries(GW_RECIPE),
    )


def gui_sbom():
    return sbom.build_sbom(
        lock_for("omniroute-gui"),
        "omniroute-gui",
        VERSION,
        system_libs=GUI_DEPENDS,
    )


def pkginfo(pkgname, pkgver, depends, provides=()):
    lines = [
        f"pkgname = {pkgname}",
        f"pkgver = {pkgver}",
        "arch = x86_64",
    ]
    lines += [f"depend = {dep}" for dep in depends]
    lines += [f"provides = {item}" for item in provides]
    return pair.fields("\n".join(lines) + "\n")


def gateway_info(pkgrel=PKGREL):
    return pkginfo(
        "omniroute-rust-bin",
        f"{VERSION}-{pkgrel}",
        ["gcc-libs", "glibc"],
        provides=[f"omniroute={VERSION}-{pkgrel}"],
    )


def gui_info(pkgrel=PKGREL, depends=None):
    return pkginfo(
        "omniroute-rust-gui",
        f"{VERSION}-{pkgrel}",
        depends
        if depends is not None
        else GUI_DEPENDS + [f"omniroute={VERSION}-{pkgrel}"],
    )


class VerifyPackagePairTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = pathlib.Path(self.tmp.name)
        self.write_sboms()

    def tearDown(self):
        self.tmp.cleanup()

    def write_sboms(self, gateway=None, gui=None):
        (self.dir / f"omniroute-rust-{VERSION}.cdx.json").write_text(
            sbom.render(gateway if gateway is not None else gateway_sbom())
        )
        (self.dir / f"omniroute-gui-{VERSION}.cdx.json").write_text(
            sbom.render(gui if gui is not None else gui_sbom())
        )

    def validate(self, gw=None, ui=None):
        return pair.validate_pair(
            gw if gw is not None else gateway_info(),
            ui if ui is not None else gui_info(),
            self.dir,
            GW_RECIPE,
            GUI_RECIPE,
            gateway_lock=lock_text_for("omniroute-rust"),
            gui_lock=lock_text_for("omniroute-gui"),
            vendored_dir=ROOT / "src/server/dashboard_assets/vendor",
            font_file=ROOT
            / "src/server/dashboard_assets/fonts/material-symbols-outlined.woff2",
        )

    def test_matched_pair_and_sbom_contents_pass(self):
        errors, version = self.validate()
        self.assertEqual(errors, [])
        self.assertEqual(version, f"{VERSION}-{PKGREL}")

    def test_mismatched_pkgrel_fails(self):
        errors, _ = self.validate(ui=gui_info(pkgrel="30"))
        self.assertTrue(any("pkgver mismatch" in e for e in errors), errors)

    def test_extra_provides_versions_fail(self):
        # Exact pin present but not alone: a second provided
        # version lets a mismatched GUI install against this
        # gateway, so presence of the exact line is not proof.
        for provides in (
            [f"omniroute={VERSION}-{PKGREL}", "omniroute=9.9.9-9"],
            [f"omniroute={VERSION}-{PKGREL}", f"omniroute={VERSION}-{PKGREL}"],
            [f"omniroute={VERSION}-{PKGREL}", "omniroute"],
            ["omniroute=9.9.9-9"],
            [],
        ):
            gw = pkginfo(
                "omniroute-rust-bin",
                f"{VERSION}-{PKGREL}",
                ["gcc-libs", "glibc"],
                provides=provides,
            )
            errors, _ = self.validate(gw=gw)
            self.assertTrue(
                any("provides" in e for e in errors), (provides, errors)
            )
        # The GUI providing the pin itself is the same failure.
        ui = pkginfo(
            "omniroute-rust-gui",
            f"{VERSION}-{PKGREL}",
            GUI_DEPENDS + [f"omniroute={VERSION}-{PKGREL}"],
            provides=[f"omniroute={VERSION}-{PKGREL}"],
        )
        errors, _ = self.validate(ui=ui)
        self.assertTrue(any("gui provides" in e for e in errors), errors)

    def test_floor_depend_is_not_an_exact_pin(self):
        depends = GUI_DEPENDS + [f"omniroute>={VERSION}-{PKGREL}"]
        errors, _ = self.validate(ui=gui_info(depends=depends))
        self.assertTrue(any("exact pin" in e for e in errors), errors)
        self.assertTrue(any("non-exact" in e for e in errors), errors)

    def test_gui_depends_must_match_recipe(self):
        depends = [d for d in GUI_DEPENDS if d != "dbus"] + [
            f"omniroute={VERSION}-{PKGREL}"
        ]
        errors, _ = self.validate(ui=gui_info(depends=depends))
        self.assertTrue(any("recipe" in e for e in errors), errors)

    def test_sbom_existence_without_content_fails(self):
        (self.dir / f"omniroute-gui-{VERSION}.cdx.json").write_text(
            '{"bomFormat":"CycloneDX","components":[{}]}\n'
        )
        errors, _ = self.validate()
        self.assertTrue(errors)

    def test_gateway_sbom_without_font_fails(self):
        doc = gateway_sbom()
        doc["components"] = [
            c
            for c in doc["components"]
            if c["name"] != "material-symbols-outlined"
        ]
        self.write_sboms(gateway=doc)
        errors, _ = self.validate()
        self.assertTrue(any("font" in e for e in errors), errors)

    def test_gui_sbom_understating_system_libs_fails(self):
        doc = gui_sbom()
        for prop in doc["metadata"]["properties"]:
            if prop["name"] == "omniroute:system-libraries":
                prop["value"] = (
                    "not-components: pkgbuild-depends=webkit2gtk-4.1,gtk3; "
                    "versions are the distro's"
                )
        self.write_sboms(gui=doc)
        errors, _ = self.validate()
        self.assertTrue(any("system-libraries" in e for e in errors), errors)

    def test_swapped_sboms_fail(self):
        self.write_sboms(gateway=gui_sbom(), gui=gateway_sbom())
        errors, _ = self.validate()
        self.assertTrue(errors)

    def test_content_cli(self):
        ok = subprocess.run(
            [
                sys.executable,
                str(HERE / "verify_sbom_content.py"),
                str(self.dir / f"omniroute-rust-{VERSION}.cdx.json"),
                "--name",
                "omniroute-rust",
                "--version",
                VERSION,
                "--lock",
                str(self._write_lock("omniroute-rust")),
                "--pkgbuild",
                str(self._write_recipe("gw", GW_RECIPE)),
                "--vendored-dir",
                str(ROOT / "src/server/dashboard_assets/vendor"),
                "--font-file",
                str(
                    ROOT
                    / "src/server/dashboard_assets/fonts"
                    / "material-symbols-outlined.woff2"
                ),
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        # Without --lock the CLI refuses the weaker content-only mode.
        weak = subprocess.run(
            [
                sys.executable,
                str(HERE / "verify_sbom_content.py"),
                str(self.dir / f"omniroute-rust-{VERSION}.cdx.json"),
                "--name",
                "omniroute-rust",
                "--version",
                VERSION,
            ],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(weak.returncode, 0)

    def _write_lock(self, root):
        path = self.dir / f"{root}.lock"
        path.write_text(lock_text_for(root))
        return path

    def _write_recipe(self, name, text):
        path = self.dir / f"PKGBUILD.{name}"
        path.write_text(text)
        return path

    def test_stripped_sbom_fails_lockfile_compare(self):
        # Right root + vendored + font, cargo components stripped:
        # content checks alone pass this; the lockfile compare
        # must not.
        doc = gateway_sbom()
        doc["components"] = [
            c
            for c in doc["components"]
            if not c["bom-ref"].startswith("pkg:cargo/")
        ]
        doc["dependencies"] = [
            d
            for d in doc["dependencies"]
            if not d["ref"].startswith("pkg:cargo/leaf")
        ]
        self.write_sboms(gateway=doc)
        errors, _ = self.validate()
        self.assertTrue(any("missing vs lockfile" in e for e in errors), errors)

    def test_tampered_checksum_license_and_vendored_hash_fail(self):
        for mutate in (
            lambda c: c.update(
                hashes=[{"alg": "SHA-256", "content": "b" * 64}]
            )
            if c["name"] == "leaf"
            else None,
            lambda c: c.update(licenses=[{"license": {"id": "MIT"}}])
            if c["name"] == "leaf"
            else None,
            lambda c: c.update(licenses=[{"license": {"id": "GPL-3.0"}}])
            if c["name"] == "preact"
            else None,
            lambda c: c.update(
                hashes=[{"alg": "SHA-256", "content": "c" * 64}]
            )
            if c["name"] == "preact-hooks"
            else None,
        ):
            doc = gateway_sbom()
            for component in doc["components"]:
                mutate(component)
            self.write_sboms(gateway=doc)
            errors, _ = self.validate()
            self.assertTrue(errors, "tampered SBOM passed")

    def test_gui_sbom_claiming_preact_hooks_fails(self):
        doc = gui_sbom()
        doc["components"].append(
            {
                "type": "library",
                "bom-ref": "pkg:generic/preact-hooks@11.3.0",
                "name": "preact-hooks",
                "version": "11.3.0",
            }
        )
        self.write_sboms(gui=doc)
        errors, _ = self.validate()
        self.assertTrue(any("preact-hooks" in e for e in errors), errors)

    def test_recipe_shrink_cannot_shrink_pinned_system_libs(self):
        # Recipe and SBOM agree with each other but not with the
        # independent pin: still fails.
        errors = content.validate_sbom(
            gateway_sbom(), "omniroute-rust", VERSION, "depends=('glibc')\n"
        )
        self.assertTrue(any("PKGBUILD depends" in e for e in errors), errors)
        shrunk = sbom.build_sbom(
            lock_for("omniroute-rust"),
            "omniroute-rust",
            VERSION,
            vendored=sbom.vendored_components(
                ROOT / "src/server/dashboard_assets/vendor"
            ),
            font=sbom.font_component(
                ROOT
                / "src/server/dashboard_assets/fonts"
                / "material-symbols-outlined.woff2"
            ),
            system_libs=["glibc"],
        )
        errors = content.validate_sbom(
            shrunk, "omniroute-rust", VERSION, "depends=('glibc')\n"
        )
        self.assertTrue(any("pinned" in e for e in errors), errors)

    @unittest.skipUnless(
        shutil.which("tar") and shutil.which("zstd"),
        "tar --zstd unavailable",
    )
    def test_cli_reads_synthetic_packages(self):
        def make_package(name, info_lines):
            stage = self.dir / name
            stage.mkdir()
            (stage / ".PKGINFO").write_text("\n".join(info_lines) + "\n")
            out = self.dir / f"{name}.pkg.tar.zst"
            subprocess.run(
                ["tar", "--zstd", "-cf", str(out), "-C", str(stage), ".PKGINFO"],
                check=True,
            )
            return out

        gateway = make_package(
            "gateway",
            [
                "pkgname = omniroute-rust-bin",
                f"pkgver = {VERSION}-{PKGREL}",
                "arch = x86_64",
                "depend = gcc-libs",
                "depend = glibc",
                f"provides = omniroute={VERSION}-{PKGREL}",
            ],
        )
        gui = make_package(
            "gui",
            [
                "pkgname = omniroute-rust-gui",
                f"pkgver = {VERSION}-{PKGREL}",
                "arch = x86_64",
            ]
            + [f"depend = {dep}" for dep in GUI_DEPENDS]
            + [f"depend = omniroute={VERSION}-{PKGREL}"],
        )
        gw_recipe = self.dir / "PKGBUILD.in"
        gw_recipe.write_text(GW_RECIPE)
        gui_recipe = self.dir / "PKGBUILD.gui"
        gui_recipe.write_text(GUI_RECIPE)
        ok = subprocess.run(
            [
                sys.executable,
                str(HERE / "verify_package_pair.py"),
                str(gateway),
                str(gui),
                str(self.dir),
                "--gateway-pkgbuild",
                str(gw_recipe),
                "--gui-pkgbuild",
                str(gui_recipe),
                "--gateway-lock",
                str(self._write_lock("omniroute-rust")),
                "--gui-lock",
                str(self._write_lock("omniroute-gui")),
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertIn("exact-pin proof OK", ok.stdout)


class ProofContainerContract(unittest.TestCase):
    """CI run 51970530258: arch_bin cmp failed on the installed
    SBOM and arch_gui namcap errored on $startdir, so the pair
    proof never ran. The archlinux container's pacman.conf
    NoExtract drops usr/share/doc/* at install time (the file is
    in the package and in pacman -Ql, just never extracted), so
    any proof script comparing the *installed* SBOM path must
    strip NoExtract before pacman -U, matching a real user
    system. namcap treats any $startdir reference as an error.
    """

    def test_installed_sbom_proofs_strip_noextract(self):
        for rel in (
            "packaging/arch/build-package.sh",
            "tools/prove_package_pair_install.sh",
        ):
            text = (ROOT / rel).read_text()
            self.assertIn('cmp "/usr/share/doc/', text, rel)
            strip = text.find("NoExtract")
            install = text.find("\npacman -U")
            self.assertGreater(strip, -1, f"{rel}: no NoExtract strip")
            self.assertLess(strip, install, f"{rel}: strip after install")

    def test_gui_pkgbuild_disables_debug_split(self):
        # Dispatch run 51972830232: namcap passed, then Collect
        # failed its exactly-one-package assert because makepkg
        # also emitted omniroute-rust-gui-debug (debug split is
        # on by default; the gateway recipe's !strip avoids it).
        text = (ROOT / "packaging/arch/gui/PKGBUILD").read_text()
        self.assertIn("'!debug'", text)

    def test_gui_pkgbuild_has_no_startdir_reference(self):
        text = (ROOT / "packaging/arch/gui/PKGBUILD").read_text()
        self.assertNotIn("$startdir", text)
        self.assertNotIn("${startdir}", text)


if __name__ == "__main__":
    unittest.main()
