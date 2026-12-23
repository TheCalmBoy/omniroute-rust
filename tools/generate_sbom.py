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

What a lockfile cannot see is disclosed, not hidden: vendored
dashboard JS (preact/hooks/htm) is added as components from the
vendor SHA256SUMS when --vendored-dir is given (hashes verified
against the files), and the embedded Material Symbols subset font
(--font-file, hash pinned below) is a component too. System
libraries are read from the packaging recipe's depends=()
(--pkgbuild, required) and named in full in a scope property —
they are NOT components with invented versions, because their
versions are the distro's. Native code inside crates (SQLite
amalgamation, ring, mimalloc) rides its crate component, and the
repo's own embedded dashboard/data assets are named in the scope
properties. The root package is not published on crates.io; its
pkg:cargo purl is an identity, flagged as such.

Deterministic: components and edges are sorted, no timestamp is
emitted, and the serial number is a UUIDv5 over a SHA-256 of the
full document content, so the same inputs always produce
byte-identical output and any content change changes the serial.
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


# Vendored dashboard JS: versions recorded where the files are
# embedded (src/server/dashboard.rs) and in THIRD-PARTY-NOTICES.md.
# preact-htm.js is this repo's own binding, not an upstream release.
VENDORED = {
    "preact.mjs": ("preact", "11.3.0", "https://github.com/preactjs/preact", "MIT"),
    "hooks.mjs": (
        "preact-hooks",
        "11.3.0",
        "https://github.com/preactjs/preact",
        "MIT",
    ),
    "htm.mjs": ("htm", "3.1.1", "https://github.com/developit/htm", "Apache-2.0"),
    "preact-htm.js": ("preact-htm-binding", None, None, "MIT"),
}

# Embedded icon font: a subset of Google's Material Symbols
# Outlined variable font (tools/subset-material-symbols.py),
# Apache-2.0, upstream version not recorded in this repo — so no
# version is emitted, but the exact subset bytes are pinned here.
# Regenerating the subset means updating this pin and
# THIRD-PARTY-NOTICES.md in the same commit; drift fails closed.
FONT_FILE = "material-symbols-outlined.woff2"
FONT_SHA256 = "7feedc5c44e517e47a493549b98a3da0627f21cb732fc94c374475a3f7c7a3e1"


def font_component(font_path):
    path = Path(font_path)
    if path.name != FONT_FILE:
        raise SbomError(f"font file must be {FONT_FILE}, got {path.name}")
    actual = hashlib.sha256(path.read_bytes()).hexdigest()
    if actual != FONT_SHA256:
        raise SbomError(
            f"font {FONT_FILE} hash {actual} != pinned {FONT_SHA256}; "
            "update FONT_SHA256 and THIRD-PARTY-NOTICES.md together"
        )
    return {
        "type": "file",
        "bom-ref": f"pkg:generic/material-symbols-outlined@subset-{actual[:12]}",
        "name": "material-symbols-outlined",
        "hashes": [{"alg": "SHA-256", "content": actual}],
        "licenses": [{"license": {"id": "Apache-2.0"}}],
        "externalReferences": [
            {"type": "vcs", "url": "https://github.com/google/material-design-icons"}
        ],
        "properties": [
            {"name": "omniroute:vendored-file", "value": FONT_FILE},
            {
                "name": "omniroute:font-subset",
                "value": "subset-of-material-symbols-outlined-variable-font;"
                "upstream-version-not-recorded-not-invented",
            },
        ],
    }


_DEPENDS_TOKEN_RE = re.compile(
    r"^[A-Za-z0-9][A-Za-z0-9@._+-]*"
    r"(?:(?:>=|<=|=|>|<)(?:[A-Za-z0-9][A-Za-z0-9._+:-]*"
    r"|\$pkgver(?:-\$pkgrel)?))?$"
)


def _parse_depends_array(text, pos):
    """Tokenize one bash array literal starting just after '('.

    Only the subset our recipes may use: whitespace, comments and
    single/double-quoted or plain tokens. Anything bash would
    expand or execute ($(..), backticks, other $vars, escapes,
    operators) fails closed instead of being silently misread --
    a regex over the raw text stops at the first ')' even inside
    quotes and cannot see a second assignment at all.
    """
    tokens = []
    i = pos
    while True:
        while i < len(text) and text[i] in " \t\r\n":
            i += 1
        if i >= len(text):
            raise SbomError("PKGBUILD depends=() is unterminated")
        char = text[i]
        if char == "#":
            newline = text.find("\n", i)
            i = len(text) if newline < 0 else newline + 1
            continue
        if char == ")":
            return tokens, i + 1
        if char in "'\"":
            end = text.find(char, i + 1)
            if end < 0:
                raise SbomError("PKGBUILD depends=() has an unterminated quote")
            token = text[i + 1 : end]
            i = end + 1
            if char == '"':
                residue = token.replace("$pkgver", "").replace("$pkgrel", "")
                if any(c in residue for c in "$`\\\""):
                    raise SbomError(
                        f"PKGBUILD depends token {token!r} uses an "
                        "expansion this parser cannot evaluate"
                    )
        else:
            end = i
            while end < len(text) and text[end] not in " \t\r\n)#":
                end += 1
            token = text[i:end]
            i = end
            if not token or any(c in token for c in "$`\\\"';&|<>*?~{}[]!"):
                raise SbomError(
                    f"PKGBUILD depends token {token!r} is not a plain "
                    "package name; quote it or simplify the recipe"
                )
        if i < len(text) and text[i] not in " \t\r\n)#":
            raise SbomError(
                "PKGBUILD depends=() uses adjacent-token concatenation, "
                "which this parser does not evaluate"
            )
        tokens.append(token)


def parse_pkgbuild_depends(text):
    """depends=() tokens from a PKGBUILD (or PKGBUILD.in template).

    The packaging recipe is one source for system libraries; the
    verifier pins the expected list independently
    (verify_sbom_content.EXPECTED_SYSTEM_LIBRARIES) so editing the
    recipe alone cannot quietly shrink the SBOM scope.

    Bash semantics for the supported subset: every top-level
    depends=() / depends+=() assignment applies in order (a later
    = replaces, += appends). An assignment anywhere else (inside
    a function, indented) is rejected rather than ignored, since
    makepkg would honor it and this parser would not.
    """
    assignments = list(re.finditer(r"(?m)^depends(\+?=)\(", text))
    if not assignments:
        raise SbomError("PKGBUILD has no depends=() declaration")
    # Every other spelling bash/makepkg would honor must fail
    # closed, not slip past the line-anchored assignments above:
    # scalar depends=glibc, `true; depends=(...)`, an env-prefix
    # assignment before it, declare/local/export depends=(...),
    # arch-specific depends_x86_64=(...) (makepkg merges it),
    # indexed depends[0]=..., unset, printf -v/read into depends,
    # and eval/source of code this parser cannot see. Comments are
    # stripped quote-aware first so a comment naming depends=()
    # is not an assignment; a quoted string spelling one fails
    # closed (simplify the recipe).
    code_lines = []
    for line in text.splitlines():
        if line.lstrip(" \t").startswith("#"):
            code_lines.append("")
            continue
        quote = None
        cut = len(line)
        for idx, char in enumerate(line):
            if quote:
                if char == quote:
                    quote = None
            elif char in "'\"":
                quote = char
            elif char == "#" and (idx == 0 or line[idx - 1] in " \t"):
                cut = idx
                break
        code_lines.append(line[:cut])
    code = "\n".join(code_lines)
    every_assignment = list(re.finditer(r"(?<![\w-])depends\+?=", code))
    if len(every_assignment) != len(assignments):
        raise SbomError(
            "PKGBUILD has a depends assignment this parser cannot "
            "evaluate (scalar, after ;/&&/env-prefix, declare/local, "
            "indented or inside a function)"
        )
    for pattern, spelling in (
        (r"(?<![\w-])depends_[A-Za-z0-9_]+\+?=", "arch-specific depends_<arch>"),
        (r"(?<![\w-])depends\[[^\]]*\]\+?=", "indexed depends[...]"),
        (
            r"(?<![\w-])(?:declare|local|export|readonly|typeset)"
            r"(?:[ \t]+-\w+)*[ \t]+depends\b",
            "declare/local/export depends",
        ),
        (r"(?<![\w-])(?:eval|source)[ \t]+[\"'./$]", "eval/source"),
        (r"(?m)(?:^|[;|&{])[ \t]*\.[ \t]+\S", "sourced file"),
        (
            r"(?<![\w-])(?:printf[ \t]+-v|read|mapfile|readarray)"
            r"(?:[ \t]+-\w+)*[ \t]+depends\b",
            "printf/read into depends",
        ),
        (r"(?<![\w-])unset(?:[ \t]+-\w+)*[ \t]+depends\b", "unset depends"),
    ):
        if re.search(pattern, code):
            raise SbomError(
                f"PKGBUILD uses {spelling}, which this parser "
                "cannot evaluate; simplify the recipe"
            )
    depends = []
    for match in assignments:
        tokens, end = _parse_depends_array(text, match.end())
        line_end = text.find("\n", end)
        trailing = text[end : len(text) if line_end < 0 else line_end].strip()
        if trailing and not trailing.startswith("#"):
            raise SbomError(
                f"PKGBUILD depends=() has trailing shell syntax: {trailing!r}"
            )
        if match.group(1) == "=":
            depends = tokens
        else:
            depends = depends + tokens
    if not depends:
        raise SbomError("PKGBUILD depends=() is empty")
    for token in depends:
        if not _DEPENDS_TOKEN_RE.match(token):
            raise SbomError(f"PKGBUILD depends token {token!r} is malformed")
    if len(set(depends)) != len(depends):
        raise SbomError(f"PKGBUILD depends=() has duplicates: {depends}")
    return depends


def system_libraries(pkgbuild_text):
    """Runtime system packages: depends=() minus the exact-pin
    virtual gateway dependency, which is this project's own pair
    contract, not a system library."""
    libs = [
        dep
        for dep in parse_pkgbuild_depends(pkgbuild_text)
        if not dep.startswith("omniroute=")
        and not dep.startswith("omniroute>=")
        and dep != "omniroute"
    ]
    if not libs:
        raise SbomError("PKGBUILD depends=() has no system libraries")
    return libs


def vendored_components(vendored_dir):
    """Components for the vendored JS, hashes from SHA256SUMS and
    verified against the files on disk. Fail closed on any drift."""
    base = Path(vendored_dir)
    sums = {}
    for line in (base / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line:
            continue
        digest, _, name = line.partition("  ")
        if not CHECKSUM_RE.match(digest) or not name:
            raise SbomError(f"malformed SHA256SUMS line: {line!r}")
        if name in sums:
            raise SbomError(f"duplicate SHA256SUMS entry for {name}")
        sums[name] = digest
    if set(sums) != set(VENDORED):
        raise SbomError(
            f"vendored files {sorted(sums)} != known set {sorted(VENDORED)}; "
            "record the new file's upstream version before shipping it"
        )
    components = []
    for filename in sorted(VENDORED):
        name, version, source, license_id = VENDORED[filename]
        actual = hashlib.sha256((base / filename).read_bytes()).hexdigest()
        if actual != sums[filename]:
            raise SbomError(
                f"vendored {filename} hash {actual} != SHA256SUMS {sums[filename]}"
            )
        component = {
            "type": "library",
            "bom-ref": f"pkg:generic/{name}@{version or 'vendored'}",
            "name": name,
            "hashes": [{"alg": "SHA-256", "content": actual}],
            "licenses": [{"license": {"id": license_id}}],
            "properties": [
                {"name": "omniroute:vendored-file", "value": filename},
            ],
        }
        if version:
            component["version"] = version
            component["purl"] = f"pkg:generic/{name}@{version}"
        if source:
            component["externalReferences"] = [
                {"type": "vcs", "url": source}
            ]
        components.append(component)
    return components


def build_sbom(packages, root_name, root_version, vendored=(), font=None,
               system_libs=()):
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

    extra = list(vendored) + ([font] if font else [])
    extra_refs = sorted(c["bom-ref"] for c in extra)
    dependencies = [
        {"ref": root_ref, "dependsOn": sorted(set(edges(root)) | set(extra_refs))}
    ]
    for pkg, component in zip(deps, components):
        dependencies.append(
            {"ref": component["bom-ref"], "dependsOn": edges(pkg)}
        )
    dependencies.sort(key=lambda d: d["ref"])

    components = components + extra
    components.sort(key=lambda c: c["bom-ref"])
    doc = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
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
                {
                    "name": "omniroute:root-purl",
                    "value": "identity-only-root-package-not-published-on-crates-io",
                },
                {
                    "name": "omniroute:system-libraries",
                    "value": (
                        "not-components: pkgbuild-depends="
                        + ",".join(system_libs)
                        + "; versions are the distro's, not recorded here; "
                        "native code inside crates (sqlite amalgamation, "
                        "ring, mimalloc) rides its crate component"
                        if system_libs
                        else "not-recorded-no-pkgbuild-given"
                    ),
                },
                {
                    "name": "omniroute:vendored-js",
                    "value": (
                        "preact/hooks/htm components from vendor SHA256SUMS"
                        if vendored
                        else "not-included-no-vendored-dir-given"
                    ),
                },
                {
                    "name": "omniroute:embedded-font",
                    "value": (
                        "material-symbols-outlined subset component, "
                        "hash-pinned in tools/generate_sbom.py"
                        if font
                        else "not-included-no-font-file-given"
                    ),
                },
                {
                    "name": "omniroute:embedded-assets",
                    "value": (
                        "repo-own dashboard JS/CSS/HTML and icon, plus "
                        "upstream-derived locale/provider/language data, "
                        "free-catalog baseline and OpenCode prompt assets "
                        "(see THIRD-PARTY-NOTICES.md) are part of the root "
                        "component, not separate components; third-party "
                        "vendored JS and the icon font above are components"
                        if root_name == "omniroute-rust"
                        else "repo-own icons and splash page are part of "
                        "the root component, not separate components; the "
                        "dashboard, vendored JS and icon font ship in the "
                        "gateway binary, not this shell"
                        if root_name == "omniroute-gui"
                        else "repo-own embedded assets are part of the "
                        "root component, not separate components"
                    ),
                },
            ],
        },
        "components": components,
        "dependencies": dependencies,
    }
    # Serial is a hash of the whole document content (every
    # component version/checksum/license, the graph and the scope
    # properties), not just the bom-ref list: two SBOMs that differ
    # anywhere must not share a serial number.
    seed = hashlib.sha256(canonical_json(doc).encode("utf-8")).hexdigest()
    doc["serialNumber"] = "urn:uuid:" + str(
        uuid.uuid5(uuid.NAMESPACE_URL, "omniroute-sbom:" + seed)
    )
    return doc


def canonical_json(doc):
    """Stable byte form for hashing/comparing SBOM documents."""
    return json.dumps(doc, sort_keys=True, separators=(",", ":"))


def render(sbom):
    return json.dumps(sbom, indent=2, sort_keys=True) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", required=True, help="path to Cargo.lock")
    parser.add_argument("--name", required=True, help="root package name")
    parser.add_argument("--version", required=True, help="root package version")
    parser.add_argument(
        "--vendored-dir",
        help="dashboard vendor dir with SHA256SUMS (gateway SBOM)",
    )
    parser.add_argument(
        "--font-file",
        help="embedded Material Symbols subset woff2 (gateway SBOM)",
    )
    parser.add_argument(
        "--pkgbuild",
        required=True,
        help="PKGBUILD/PKGBUILD.in whose depends=() names the "
        "system libraries for the SBOM scope",
    )
    parser.add_argument("--output", help="output path (default: stdout)")
    args = parser.parse_args(argv)
    try:
        # The shipped binaries have fixed embedded-asset contracts:
        # the gateway embeds vendored JS + the icon font, the GUI
        # shell embeds neither (the gateway serves the dashboard).
        # Generating either SBOM without its contract is an error,
        # not a quieter SBOM.
        if args.name == "omniroute-rust" and not (
            args.vendored_dir and args.font_file
        ):
            raise SbomError(
                "gateway SBOM requires --vendored-dir and --font-file"
            )
        if args.name == "omniroute-gui" and (args.vendored_dir or args.font_file):
            raise SbomError(
                "GUI SBOM must not claim the gateway's vendored JS/font"
            )
        packages = parse_lock(Path(args.lock).read_text(encoding="utf-8"))
        vendored = (
            vendored_components(args.vendored_dir) if args.vendored_dir else ()
        )
        font = font_component(args.font_file) if args.font_file else None
        system_libs = system_libraries(
            Path(args.pkgbuild).read_text(encoding="utf-8")
        )
        text = render(
            build_sbom(
                packages,
                args.name,
                args.version,
                vendored=vendored,
                font=font,
                system_libs=system_libs,
            )
        )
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
