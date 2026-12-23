#!/usr/bin/env python3
"""Exact-pin pair proof for a gateway+GUI Arch package pair.

Publish gate (not a merge gate): before a matched pair is claimed
published, prove from the built packages themselves that

- both carry the same pkgver-pkgrel and the expected pkgname/arch,
- the gateway provides the exact virtual `omniroute=<ver>-<rel>`,
- the GUI depends on that exact virtual (never a floor),
- each package's depends=() matches its packaging recipe and
  the independently pinned system-library list, and
- both SBOMs beside the packages regenerate exactly from their
  lockfiles (components/versions/checksums/vendored hashes/
  licenses — see tools/verify_sbom_content.py), not merely exist.

Metadata alone does not prove pacman will install the pair;
tools/prove_package_pair_install.sh does that in an Arch
container (pair install without -dd, mismatched negatives) and
the publish job requires both.

Reads `.PKGINFO` out of each `.pkg.tar.zst` (via `tar --zstd`, or
`bsdtar` when present). Exits non-zero with the mismatch named.
Usage: verify_package_pair.py <gateway.pkg.tar.zst> <gui.pkg.tar.zst>
       [sbom-dir] [--gateway-pkgbuild PATH] [--gui-pkgbuild PATH]
       [--gateway-lock PATH] [--gui-lock PATH]
       [--vendored-dir DIR] [--font-file PATH]
Lock/vendored/font default to this repo's committed inputs.
"""

import argparse
import importlib.util
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent


def _load(module_name):
    spec = importlib.util.spec_from_file_location(
        module_name, HERE / f"{module_name}.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


generate_sbom = _load("generate_sbom")
verify_sbom_content = _load("verify_sbom_content")


def pkginfo(path):
    for cmd in (
        ["bsdtar", "-xOf", str(path), ".PKGINFO"],
        ["tar", "--zstd", "-xOf", str(path), ".PKGINFO"],
    ):
        if shutil.which(cmd[0]):
            out = subprocess.run(cmd, capture_output=True, text=True)
            if out.returncode == 0:
                return out.stdout
    raise SystemExit(f"verify_package_pair: cannot read .PKGINFO from {path}")


def fields(text):
    parsed = {}
    for line in text.splitlines():
        if " = " in line:
            key, value = line.split(" = ", 1)
            parsed.setdefault(key.strip(), []).append(value.strip())
    return parsed


def validate_pair(
    gw,
    ui,
    sbom_dir,
    gateway_pkgbuild=None,
    gui_pkgbuild=None,
    gateway_lock=None,
    gui_lock=None,
    vendored_dir=None,
    font_file=None,
):
    """gw/ui are parsed .PKGINFO dicts; pkgbuild/lock args are
    texts or None. Returns (errors, gateway_version)."""
    errors = []

    def one(parsed, key, label):
        values = parsed.get(key, [])
        if len(values) != 1:
            errors.append(f"{label}: expected exactly one {key}, found {values}")
            return None
        return values[0]

    gw_name = one(gw, "pkgname", "gateway")
    if gw_name and gw_name not in ("omniroute-rust-bin", "omniroute-rust"):
        errors.append(f"gateway pkgname {gw_name} is not a gateway channel")
    ui_name = one(ui, "pkgname", "gui")
    if ui_name and ui_name != "omniroute-rust-gui":
        errors.append(f"gui pkgname {ui_name} != omniroute-rust-gui")
    for parsed, label in ((gw, "gateway"), (ui, "gui")):
        arch = one(parsed, "arch", label)
        if arch and arch != "x86_64":
            errors.append(f"{label} arch {arch} != x86_64")
    gw_ver = one(gw, "pkgver", "gateway")
    ui_ver = one(ui, "pkgver", "gui")
    if gw_ver and ui_ver and gw_ver != ui_ver:
        errors.append(f"pkgver mismatch: gateway {gw_ver} != gui {ui_ver}")
    if gw_ver and not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-[0-9]+(\.[0-9]+)?", gw_ver):
        errors.append(f"gateway pkgver {gw_ver!r} is not <semver>-<pkgrel>")
    exact = f"omniroute={gw_ver}" if gw_ver else None
    # Exactly the one exact virtual, nothing else: an extra
    # provides version (omniroute=<other>) beside the exact one
    # would let a mismatched GUI install against this gateway,
    # which is the whole pair contract failing open.
    if exact and gw.get("provides", []) != [exact]:
        errors.append(
            f"gateway provides {gw.get('provides')} != exactly [{exact}]"
        )
    if ui.get("provides"):
        errors.append(
            f"gui provides {ui.get('provides')} != [] "
            "(the GUI must not provide its own gateway pin)"
        )
    if exact and exact not in ui.get("depend", []):
        errors.append(f"gui depend {ui.get('depend')} lacks exact pin {exact}")
    for depend in ui.get("depend", []):
        if depend.startswith("omniroute") and depend != exact:
            errors.append(f"gui has a non-exact omniroute depend: {depend}")
    # Built depends must match the recipe that supposedly built
    # them (the GUI recipe's omniroute= token is unexpanded there).
    for parsed, label, recipe in (
        (gw, "gateway", gateway_pkgbuild),
        (ui, "gui", gui_pkgbuild),
    ):
        if recipe is None:
            continue
        try:
            recipe_depends = generate_sbom.parse_pkgbuild_depends(recipe)
        except generate_sbom.SbomError as exc:
            errors.append(f"{label} recipe: {exc}")
            continue
        expected = {
            exact if dep.startswith("omniroute=") else dep
            for dep in recipe_depends
        }
        actual = set(parsed.get("depend", []))
        if actual != expected:
            errors.append(
                f"{label} depend {sorted(actual)} != recipe "
                f"depends {sorted(expected)}"
            )
    # Built depends must also match the independently pinned
    # system libraries, so a recipe edit alone cannot shrink
    # what the pair declares (the recipe check above would
    # happily agree with the edited recipe).
    pinned = verify_sbom_content.EXPECTED_SYSTEM_LIBRARIES
    if set(gw.get("depend", [])) != set(pinned["omniroute-rust"]):
        errors.append(
            f"gateway depend {sorted(gw.get('depend', []))} != pinned "
            f"system libraries {pinned['omniroute-rust']}"
        )
    gui_expected = set(pinned["omniroute-gui"]) | ({exact} if exact else set())
    if set(ui.get("depend", [])) != gui_expected:
        errors.append(
            f"gui depend {sorted(ui.get('depend', []))} != pinned "
            f"system libraries + exact pin {sorted(gui_expected)}"
        )
    version = gw_ver.rsplit("-", 1)[0] if gw_ver else ""
    sbom_dir = Path(sbom_dir)
    for filename, root_name, recipe, lock, vendored, font in (
        (
            f"omniroute-rust-{version}.cdx.json",
            "omniroute-rust",
            gateway_pkgbuild,
            gateway_lock,
            vendored_dir,
            font_file,
        ),
        (
            f"omniroute-gui-{version}.cdx.json",
            "omniroute-gui",
            gui_pkgbuild,
            gui_lock,
            None,
            None,
        ),
    ):
        candidate = sbom_dir / filename
        if not candidate.is_file() or candidate.stat().st_size == 0:
            errors.append(f"missing or empty SBOM: {candidate}")
            continue
        for error in verify_sbom_content.validate_file(
            candidate,
            root_name,
            version,
            recipe,
            lock_text=lock,
            vendored_dir=vendored,
            font_file=font,
        ):
            errors.append(f"{filename}: {error}")
    return errors, gw_ver


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gateway")
    parser.add_argument("gui")
    parser.add_argument("sbom_dir", nargs="?")
    parser.add_argument("--gateway-pkgbuild")
    parser.add_argument("--gui-pkgbuild")
    repo = HERE.parent
    parser.add_argument("--gateway-lock", default=str(repo / "Cargo.lock"))
    parser.add_argument(
        "--gui-lock", default=str(repo / "src-tauri" / "Cargo.lock")
    )
    parser.add_argument(
        "--vendored-dir",
        default=str(repo / "src/server/dashboard_assets/vendor"),
    )
    parser.add_argument(
        "--font-file",
        default=str(
            repo
            / "src/server/dashboard_assets/fonts"
            / "material-symbols-outlined.woff2"
        ),
    )
    args = parser.parse_args(argv)
    gateway, gui = Path(args.gateway), Path(args.gui)
    sbom_dir = Path(args.sbom_dir) if args.sbom_dir else gateway.parent

    def recipe(path):
        return Path(path).read_text(encoding="utf-8") if path else None

    try:
        errors, gw_ver = validate_pair(
            fields(pkginfo(gateway)),
            fields(pkginfo(gui)),
            sbom_dir,
            recipe(args.gateway_pkgbuild),
            recipe(args.gui_pkgbuild),
            gateway_lock=recipe(args.gateway_lock),
            gui_lock=recipe(args.gui_lock),
            vendored_dir=args.vendored_dir,
            font_file=args.font_file,
        )
    except OSError as exc:
        print(f"verify_package_pair: {exc}", file=sys.stderr)
        return 2
    if errors:
        for error in errors:
            print(f"verify_package_pair: {error}", file=sys.stderr)
        return 1
    print(
        f"package pair exact-pin proof OK: omniroute={gw_ver} "
        "(gateway+GUI, both SBOMs regenerated from lockfiles)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
