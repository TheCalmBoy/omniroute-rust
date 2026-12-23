#!/usr/bin/env python3
"""Generate a deterministic CycloneDX SBOM from a Cargo.lock file.

Standard library only, no network. The lockfile is the whole input:
every resolved package becomes a component with its crates.io
checksum, and the dependency edges recorded in the lockfile become
the CycloneDX dependency graph.

Honest scope, stated in the output itself: a Cargo.lock records the
full resolved set, including dev-dependencies and packages for other
platforms, so the SBOM is a superset of what is linked into the
shipped binary. Cargo.lock carries no license data, so no license
field is emitted (inventing one would be a label, not evidence);
per-crate licenses remain THIRD-PARTY-NOTICES.md territory.

Deterministic: components and edges are sorted, no timestamp is
emitted, and the serial number is a UUIDv5 over the component set,
so the same lockfile always produces byte-identical output.
"""

import argparse
import hashlib
import json
import re
import sys
import tomllib
import urllib.parse
import uuid
from pathlib import Path

CHECKSUM_RE = re.compile(r"^[0-9a-f]{64}$")
# Cargo.lock dependency strings: "name", "name version", or
# "name version (source)".
DEP_RE = re.compile(r"^(\S+)(?: (\S+)(?: \(.+\))?)?$")


class SbomError(Exception):
    pass


def purl(name, version):
    return "pkg:cargo/{}@{}".format(
        urllib.parse.quote(name, safe=""), urllib.parse.quote(version, safe="")
    )


def parse_lock(text):
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        raise SbomError(f"invalid Cargo.lock TOML: {exc}") from exc
    packages = data.get("package")
    if not isinstance(packages, list) or not packages:
        raise SbomError("Cargo.lock has no [[package]] entries")
    for pkg in packages:
        if not isinstance(pkg.get("name"), str) or not pkg["name"]:
            raise SbomError(f"package without a name: {pkg!r}")
        if not isinstance(pkg.get("version"), str) or not pkg["version"]:
            raise SbomError(f"package {pkg['name']} without a version")
        checksum = pkg.get("checksum")
        if checksum is not None and not CHECKSUM_RE.match(str(checksum)):
            raise SbomError(
                f"package {pkg['name']} {pkg['version']} has a "
                f"non-SHA-256 checksum: {checksum!r}"
            )
        deps = pkg.get("dependencies", [])
        if not isinstance(deps, list) or not all(isinstance(d, str) for d in deps):
            raise SbomError(f"package {pkg['name']} has malformed dependencies")
    return packages


def bom_ref(pkg, seen):
    ref = purl(pkg["name"], pkg["version"])
    if ref in seen:
        # Same name+version resolved twice (different source): the
        # checksum, or source when there is none, disambiguates.
        suffix = pkg.get("checksum") or hashlib.sha256(
            str(pkg.get("source", "")).encode()
        ).hexdigest()
        ref = f"{ref}#{suffix}"
    if ref in seen:
        raise SbomError(f"duplicate package identity in lockfile: {ref}")
    seen.add(ref)
    return ref


def build_sbom(packages, root_name, root_version):
    roots = [
        p
        for p in packages
        if p["name"] == root_name and p["version"] == root_version and "source" not in p
    ]
    if len(roots) != 1:
        raise SbomError(
            f"expected exactly one source-less root package "
            f"{root_name} {root_version}, found {len(roots)}"
        )
    root = roots[0]
    deps = [p for p in packages if p is not root]
    deps.sort(key=lambda p: (p["name"], p["version"], p.get("checksum", "")))

    seen = set()
    root_ref = bom_ref(root, seen)
    refs = {}
    components = []
    for pkg in deps:
        ref = bom_ref(pkg, seen)
        refs.setdefault(pkg["name"], []).append((pkg["version"], ref))
        component = {
            "type": "library",
            "bom-ref": ref,
            "name": pkg["name"],
            "version": pkg["version"],
            "purl": purl(pkg["name"], pkg["version"]),
        }
        if pkg.get("checksum"):
            component["hashes"] = [
                {"alg": "SHA-256", "content": pkg["checksum"]}
            ]
        if pkg.get("source"):
            component["properties"] = [
                {"name": "cargo:source", "value": pkg["source"]}
            ]
        components.append(component)
    refs.setdefault(root["name"], []).append((root["version"], root_ref))

    def resolve(dep_string, owner):
        match = DEP_RE.match(dep_string)
        if not match:
            raise SbomError(f"{owner}: unparseable dependency {dep_string!r}")
        name, version = match.group(1), match.group(2)
        candidates = refs.get(name, [])
        if version is not None:
            candidates = [c for c in candidates if c[0] == version]
        if len(candidates) != 1:
            raise SbomError(
                f"{owner}: dependency {dep_string!r} resolves to "
                f"{len(candidates)} lockfile packages, expected 1"
            )
        return candidates[0][1]

    def edges(pkg):
        owner = f"{pkg['name']} {pkg['version']}"
        return sorted({resolve(d, owner) for d in pkg.get("dependencies", [])})

    dependencies = [{"ref": root_ref, "dependsOn": edges(root)}]
    for pkg, component in zip(deps, components):
        dependencies.append(
            {"ref": component["bom-ref"], "dependsOn": edges(pkg)}
        )
    dependencies.sort(key=lambda d: d["ref"])

    serial_seed = "\n".join(
        [root_ref] + [c["bom-ref"] for c in components]
    )
    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": "urn:uuid:"
        + str(uuid.uuid5(uuid.NAMESPACE_URL, serial_seed)),
        "version": 1,
        "metadata": {
            "tools": [
                {
                    "vendor": "omniroute-rust",
                    "name": "tools/generate_sbom.py",
                    "version": "1",
                }
            ],
            "component": {
                "type": "application",
                "bom-ref": root_ref,
                "name": root_name,
                "version": root_version,
                "purl": purl(root_name, root_version),
            },
            "properties": [
                {
                    "name": "omniroute:sbom-scope",
                    "value": "cargo-lock-resolved-set-including-dev-and-other-platform",
                },
                {
                    "name": "omniroute:license-data",
                    "value": "absent-from-cargo-lock-not-invented",
                },
            ],
        },
        "components": components,
        "dependencies": dependencies,
    }


def render(sbom):
    return json.dumps(sbom, indent=2, sort_keys=True) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", required=True, help="path to Cargo.lock")
    parser.add_argument("--name", required=True, help="root package name")
    parser.add_argument("--version", required=True, help="root package version")
    parser.add_argument("--output", help="output path (default: stdout)")
    args = parser.parse_args(argv)
    try:
        packages = parse_lock(Path(args.lock).read_text(encoding="utf-8"))
        text = render(build_sbom(packages, args.name, args.version))
    except (OSError, SbomError) as exc:
        print(f"generate_sbom: {exc}", file=sys.stderr)
        return 2
    if args.output:
        out = Path(args.output)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
