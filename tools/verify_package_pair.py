#!/usr/bin/env python3
"""Exact-pin pair proof for a gateway+GUI Arch package pair.

Publish gate (not a merge gate): before a matched pair is claimed
published, prove from the built packages themselves that

- both carry the same pkgver-pkgrel,
- the gateway provides the exact virtual `omniroute=<ver>-<rel>`,
- the GUI depends on that exact virtual (never a floor), and
- both SBOMs are present beside the packages.

Reads `.PKGINFO` out of each `.pkg.tar.zst` (via `tar --zstd`, or
`bsdtar` when present). Exits non-zero with the mismatch named.
Usage: verify_package_pair.py <gateway.pkg.tar.zst> <gui.pkg.tar.zst> [sbom-dir]
"""

import re
import shutil
import subprocess
import sys
from pathlib import Path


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


def main(argv):
    if len(argv) not in (3, 4):
        print(__doc__, file=sys.stderr)
        return 2
    gateway, gui = Path(argv[1]), Path(argv[2])
    sbom_dir = Path(argv[3]) if len(argv) == 4 else gateway.parent
    gw = fields(pkginfo(gateway))
    ui = fields(pkginfo(gui))
    errors = []

    def one(parsed, key, label):
        values = parsed.get(key, [])
        if len(values) != 1:
            errors.append(f"{label}: expected exactly one {key}, found {values}")
            return None
        return values[0]

    gw_ver = one(gw, "pkgver", "gateway")
    ui_ver = one(ui, "pkgver", "gui")
    if gw_ver and ui_ver and gw_ver != ui_ver:
        errors.append(f"pkgver mismatch: gateway {gw_ver} != gui {ui_ver}")
    if gw_ver and not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-[0-9]+(\.[0-9]+)?", gw_ver):
        errors.append(f"gateway pkgver {gw_ver!r} is not <semver>-<pkgrel>")
    exact = f"omniroute={gw_ver}" if gw_ver else None
    if exact and exact not in gw.get("provides", []):
        errors.append(
            f"gateway provides {gw.get('provides')} lacks exact {exact}"
        )
    if exact and exact not in ui.get("depend", []):
        errors.append(f"gui depend {ui.get('depend')} lacks exact pin {exact}")
    for depend in ui.get("depend", []):
        if depend.startswith("omniroute") and depend != exact:
            errors.append(f"gui has a non-exact omniroute depend: {depend}")
    version = gw_ver.rsplit("-", 1)[0] if gw_ver else ""
    for sbom in (
        f"omniroute-rust-{version}.cdx.json",
        f"omniroute-gui-{version}.cdx.json",
    ):
        candidate = sbom_dir / sbom
        if not candidate.is_file() or candidate.stat().st_size == 0:
            errors.append(f"missing or empty SBOM: {candidate}")
    if errors:
        for error in errors:
            print(f"verify_package_pair: {error}", file=sys.stderr)
        return 1
    print(f"package pair exact-pin proof OK: omniroute={gw_ver} (gateway+GUI, both SBOMs)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
