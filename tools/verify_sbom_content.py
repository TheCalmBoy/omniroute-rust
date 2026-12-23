#!/usr/bin/env python3
"""Content checks for a generated CycloneDX SBOM (not existence).

The strong check is regenerate-and-compare: given the lockfile
(and, for the gateway, the vendored-JS dir and font file), the
expected SBOM is rebuilt from those inputs and the document under
test must equal it exactly -- every component, version, checksum,
vendored hash, license, dependency edge, scope property and the
content-hash serial. A stripped SBOM that merely names the right
root and vendored files therefore fails, as does one generated
from a different lockfile.

Without a lockfile only the structural/content checks run; the
CLI refuses that weaker mode (every gate passes --lock).

System libraries are pinned below independently of the PKGBUILD:
deriving the expected list from the same recipe the SBOM was
generated from would let a recipe edit shrink both sides at once.
Changing a recipe's depends=() means updating the pin here in the
same commit, deliberately.

Usage: verify_sbom_content.py <sbom.cdx.json> --name <root>
       --version <pkgver> --lock <Cargo.lock> --pkgbuild <PKGBUILD>
       [--vendored-dir <dir> --font-file <woff2>]
"""

import argparse
import hashlib
import importlib.util
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location(
    "generate_sbom", HERE / "generate_sbom.py"
)
generate_sbom = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(generate_sbom)

SHA256_RE = re.compile(r"^[0-9a-f]{64}$")

# Independent pin of each shipped package's runtime system
# libraries (PKGBUILD depends=() minus the exact-pin virtual).
EXPECTED_SYSTEM_LIBRARIES = {
    "omniroute-rust": ["gcc-libs", "glibc"],
    "omniroute-gui": [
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
}

# Gateway-only embedded components; the GUI shell must claim none.
GATEWAY_ONLY = (
    "material-symbols-outlined",
    "preact",
    "preact-hooks",
    "htm",
    "preact-htm-binding",
)


def _props(doc):
    return {
        p.get("name"): p.get("value", "")
        for p in doc.get("metadata", {}).get("properties", [])
        if isinstance(p, dict)
    }


def _license_ids(component):
    return [
        entry.get("license", {}).get("id")
        for entry in component.get("licenses", [])
        if isinstance(entry, dict)
    ]


def validate_sbom(doc, root_name, root_version, pkgbuild_text=None):
    """Structural/content errors (empty means the SBOM is the one
    this binary is supposed to ship, modulo the lockfile compare
    in validate_against_lock)."""
    errors = []
    if not isinstance(doc, dict):
        return ["SBOM is not a JSON object"]
    if doc.get("bomFormat") != "CycloneDX":
        errors.append(f"bomFormat is {doc.get('bomFormat')!r}, not CycloneDX")
    if doc.get("specVersion") != "1.5":
        errors.append(f"specVersion is {doc.get('specVersion')!r}, not 1.5")
    if not str(doc.get("serialNumber", "")).startswith("urn:uuid:"):
        errors.append("serialNumber missing or not a urn:uuid")
    root = doc.get("metadata", {}).get("component", {})
    if root.get("name") != root_name or root.get("version") != root_version:
        errors.append(
            f"root component is {root.get('name')} {root.get('version')}, "
            f"expected {root_name} {root_version}"
        )
    components = doc.get("components")
    if not isinstance(components, list) or not components:
        return errors + ["components missing or empty"]
    refs = [c.get("bom-ref") for c in components if isinstance(c, dict)]
    if len(refs) != len(components) or any(not r for r in refs):
        errors.append("a component has no bom-ref")
    if len(set(refs)) != len(refs):
        errors.append("duplicate component bom-refs")
    by_name = {}
    for component in components:
        if not isinstance(component, dict):
            continue
        if component.get("name"):
            by_name.setdefault(component["name"], []).append(component)
        for digest in component.get("hashes", []):
            if digest.get("alg") != "SHA-256" or not SHA256_RE.match(
                str(digest.get("content", ""))
            ):
                errors.append(
                    f"component {component.get('name')} has a "
                    "non-SHA-256 hash"
                )
        # Cargo.lock carries no license data: a cargo component
        # claiming licenses is inventing them.
        if str(component.get("bom-ref", "")).startswith("pkg:cargo/") and (
            "licenses" in component
        ):
            errors.append(
                f"cargo component {component.get('name')} claims "
                "licenses the lockfile does not record"
            )
    # Dependency graph must only reference known components/root.
    known = set(refs) | {root.get("bom-ref")}
    root_depends = set()
    for entry in doc.get("dependencies", []):
        if entry.get("ref") not in known:
            errors.append(f"dependency ref {entry.get('ref')} is unknown")
        for target in entry.get("dependsOn", []):
            if target not in known:
                errors.append(f"dependsOn ref {target} is unknown")
        if entry.get("ref") == root.get("bom-ref"):
            root_depends = set(entry.get("dependsOn", []))
    if not root_depends:
        errors.append("root component has no dependency edges")

    props = _props(doc)
    for required in (
        "omniroute:sbom-scope",
        "omniroute:system-libraries",
        "omniroute:vendored-js",
        "omniroute:embedded-font",
        "omniroute:embedded-assets",
    ):
        if required not in props:
            errors.append(f"scope property {required} missing")
    scope = props.get("omniroute:system-libraries", "")
    match = re.search(r"pkgbuild-depends=([^;]+)", scope)
    listed = match.group(1).split(",") if match else []
    pinned = EXPECTED_SYSTEM_LIBRARIES.get(root_name)
    if pinned is not None and listed != pinned:
        errors.append(
            f"system-libraries {listed} != pinned {pinned} "
            "(update EXPECTED_SYSTEM_LIBRARIES deliberately with "
            "any recipe depends change)"
        )
    if pkgbuild_text is not None:
        try:
            recipe = generate_sbom.system_libraries(pkgbuild_text)
        except generate_sbom.SbomError as exc:
            errors.append(f"cannot derive system libraries: {exc}")
            recipe = []
        if listed != recipe:
            errors.append(
                f"system-libraries {listed} != PKGBUILD depends {recipe}"
            )
    elif not listed:
        errors.append("system-libraries scope names no packages")

    if root_name == "omniroute-rust":
        # Vendored JS: exact version, license, file property and a
        # SHA-256 hash (the hash value itself is checked against
        # the files on disk by the lockfile regenerate-compare).
        expected_vendored = {
            name: (version, license_id, filename)
            for filename, (name, version, _source, license_id) in (
                generate_sbom.VENDORED.items()
            )
        }
        for name, (version, license_id, filename) in expected_vendored.items():
            found = by_name.get(name, [])
            if len(found) != 1:
                errors.append(f"vendored component {name} missing/duplicated")
                continue
            component = found[0]
            if version and component.get("version") != version:
                errors.append(f"vendored {name} version is not {version}")
            if not version and "version" in component:
                errors.append(f"vendored {name} version invented")
            if _license_ids(component) != [license_id]:
                errors.append(
                    f"vendored {name} licenses {_license_ids(component)} "
                    f"!= [{license_id}]"
                )
            hashes = [
                h.get("content")
                for h in component.get("hashes", [])
                if h.get("alg") == "SHA-256"
            ]
            if len(hashes) != 1 or not SHA256_RE.match(str(hashes[0])):
                errors.append(f"vendored {name} has no single SHA-256 hash")
            file_props = [
                p.get("value")
                for p in component.get("properties", [])
                if p.get("name") == "omniroute:vendored-file"
            ]
            if file_props != [filename]:
                errors.append(f"vendored {name} file property != {filename}")
            if component.get("bom-ref") not in root_depends:
                errors.append(f"root does not depend on vendored {name}")
        font = by_name.get("material-symbols-outlined", [])
        if len(font) != 1:
            errors.append("embedded font component missing/duplicated")
        else:
            hashes = [
                h.get("content")
                for h in font[0].get("hashes", [])
                if h.get("alg") == "SHA-256"
            ]
            if hashes != [generate_sbom.FONT_SHA256]:
                errors.append("embedded font hash is not the pinned subset")
            if _license_ids(font[0]) != ["Apache-2.0"]:
                errors.append("embedded font license is not Apache-2.0")
            if font[0].get("bom-ref") not in root_depends:
                errors.append("root does not depend on the embedded font")
            if "version" in font[0]:
                errors.append("font version invented; upstream is unrecorded")
        if "not-included" in props.get("omniroute:embedded-font", ""):
            errors.append("embedded-font scope says not included")
        if "not-included" in props.get("omniroute:vendored-js", ""):
            errors.append("vendored-js scope says not included")
    if root_name == "omniroute-gui":
        # The shell must not claim the gateway's embedded assets;
        # a swapped SBOM fails here, not just a missing one.
        for name in GATEWAY_ONLY:
            if name in by_name:
                errors.append(f"GUI SBOM claims gateway component {name}")
    return errors


def _diff_summary(doc, expected):
    """Name what differs, bounded: component sets and fields."""
    errors = []
    actual = {c.get("bom-ref"): c for c in doc.get("components", [])}
    wanted = {c.get("bom-ref"): c for c in expected.get("components", [])}
    for ref in sorted(set(wanted) - set(actual))[:10]:
        errors.append(f"component missing vs lockfile: {ref}")
    for ref in sorted(set(actual) - set(wanted))[:10]:
        errors.append(f"component not in lockfile: {ref}")
    for ref in sorted(set(actual) & set(wanted)):
        if actual[ref] != wanted[ref]:
            fields = sorted(
                key
                for key in set(actual[ref]) | set(wanted[ref])
                if actual[ref].get(key) != wanted[ref].get(key)
            )
            errors.append(
                f"component {ref} differs from lockfile in {fields} "
                f"(sbom={ {k: actual[ref].get(k) for k in fields} } "
                f"lockfile={ {k: wanted[ref].get(k) for k in fields} })"
            )
            if len(errors) >= 12:
                break
    if doc.get("dependencies") != expected.get("dependencies"):
        errors.append("dependency graph differs from lockfile")
    if doc.get("metadata") != expected.get("metadata"):
        errors.append("metadata/scope properties differ from regeneration")
    if doc.get("serialNumber") != expected.get("serialNumber"):
        errors.append(
            "serialNumber does not match the content hash of the "
            "regenerated SBOM"
        )
    return errors


def validate_against_lock(
    doc,
    root_name,
    root_version,
    lock_text,
    pkgbuild_text,
    vendored_dir=None,
    font_file=None,
):
    """Regenerate the expected SBOM from the lockfile (+ vendored
    dir/font for the gateway) and require exact equality."""
    try:
        packages = generate_sbom.parse_lock(lock_text)
        vendored = (
            generate_sbom.vendored_components(vendored_dir)
            if vendored_dir
            else ()
        )
        font = generate_sbom.font_component(font_file) if font_file else None
        system_libs = generate_sbom.system_libraries(pkgbuild_text)
        expected = generate_sbom.build_sbom(
            packages,
            root_name,
            root_version,
            vendored=vendored,
            font=font,
            system_libs=system_libs,
        )
    except (OSError, generate_sbom.SbomError) as exc:
        return [f"cannot regenerate SBOM from lockfile: {exc}"]
    if generate_sbom.canonical_json(doc) == generate_sbom.canonical_json(
        expected
    ):
        return []
    return _diff_summary(doc, expected) or [
        "SBOM differs from the lockfile regeneration"
    ]


def validate_file(
    path,
    root_name,
    root_version,
    pkgbuild_text=None,
    lock_text=None,
    vendored_dir=None,
    font_file=None,
):
    try:
        doc = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return [f"cannot parse SBOM {path}: {exc}"]
    errors = validate_sbom(doc, root_name, root_version, pkgbuild_text)
    if lock_text is not None:
        if pkgbuild_text is None:
            errors.append("lockfile compare requires the PKGBUILD text")
        else:
            errors += validate_against_lock(
                doc,
                root_name,
                root_version,
                lock_text,
                pkgbuild_text,
                vendored_dir=vendored_dir,
                font_file=font_file,
            )
    return errors


def sbom_sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sbom")
    parser.add_argument("--name", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--pkgbuild", required=True)
    parser.add_argument("--lock", required=True)
    parser.add_argument("--vendored-dir")
    parser.add_argument("--font-file")
    args = parser.parse_args(argv)
    # Embedded-asset contract, same as the generator: the gateway
    # SBOM is only verifiable with its vendored JS + font inputs,
    # the GUI SBOM must not claim them.
    if args.name == "omniroute-rust" and not (
        args.vendored_dir and args.font_file
    ):
        print(
            "verify_sbom_content: gateway SBOM requires "
            "--vendored-dir and --font-file",
            file=sys.stderr,
        )
        return 2
    if args.name == "omniroute-gui" and (args.vendored_dir or args.font_file):
        print(
            "verify_sbom_content: GUI SBOM must not claim the "
            "gateway's vendored JS/font",
            file=sys.stderr,
        )
        return 2
    try:
        pkgbuild_text = Path(args.pkgbuild).read_text(encoding="utf-8")
        lock_text = Path(args.lock).read_text(encoding="utf-8")
    except OSError as exc:
        print(f"verify_sbom_content: {exc}", file=sys.stderr)
        return 2
    errors = validate_file(
        args.sbom,
        args.name,
        args.version,
        pkgbuild_text,
        lock_text=lock_text,
        vendored_dir=args.vendored_dir,
        font_file=args.font_file,
    )
    if errors:
        for error in errors:
            print(f"verify_sbom_content: {error}", file=sys.stderr)
        return 1
    print(
        f"SBOM content OK: {args.sbom} ({args.name} {args.version}, "
        f"regenerated from {args.lock}, sha256 {sbom_sha256(args.sbom)})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
