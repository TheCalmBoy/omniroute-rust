#!/usr/bin/env python3
"""Regenerate the embedded Material Symbols subset from a full upstream font.

The full variable font is ~4MB of binary (and RSS once served); the
dashboard references only a few hundred icon ligatures and uses exactly
one variation point (FILL 0/1, wght 400, GRAD 0, opsz 24 -- see app.css
and pages/shell.js). This script:

1. scans the dashboard assets + providers.json for identifier tokens
   that name a glyph in the source font (over-inclusive on purpose: a
   JS identifier that happens to be an icon name costs one glyph, a
   missing icon costs a broken ligature),
2. subsets to those glyphs plus the ligature component characters,
   with --no-layout-closure (without it, closure from a-z pulls every
   icon whose name is spelled with retained letters -- i.e. all of
   them),
3. pins wght/GRAD/opsz to the used values, keeping the FILL axis so
   the pinned-sidebar filled push_pin still renders filled.

Usage:
  python3 tools/subset-material-symbols.py <full-material-symbols.woff2>
      [--out src/server/dashboard_assets/fonts/material-symbols-outlined.woff2]

Requires fontTools (pip install fonttools brotli). The source is the
upstream Material Symbols Outlined variable font; it is not kept in
the repo, which is the point.
"""
import argparse
import glob
import os
import re
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ASSETS = os.path.join(ROOT, "src/server/dashboard_assets")


def referenced_icons(source_font):
    from fontTools.ttLib import TTFont

    glyphs = {g for g in TTFont(source_font).getGlyphOrder() if "." not in g}
    files = []
    for pattern in ("app.js", "index.html", "providers.json",
                    "pages/*.js", "ui/*.js"):
        files += glob.glob(os.path.join(ASSETS, pattern))
    tokens = set()
    for path in files:
        with open(path, errors="ignore") as fh:
            tokens |= set(re.findall(r"[a-z][a-z0-9_]{1,45}", fh.read()))
    return sorted(tokens & glyphs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", help="full upstream variable font (.woff2)")
    parser.add_argument(
        "--out",
        default=os.path.join(ASSETS, "fonts/material-symbols-outlined.woff2"),
    )
    args = parser.parse_args()

    icons = referenced_icons(args.source)
    # push_pin is the one icon rendered with FILL 1 (pinned sidebar).
    glyphs = icons + ["push_pin.fill"]
    print(f"{len(icons)} referenced icons")
    with tempfile.TemporaryDirectory() as tmp:
        glyphs_file = os.path.join(tmp, "glyphs.txt")
        with open(glyphs_file, "w") as fh:
            fh.write("\n".join(glyphs))
        subset = os.path.join(tmp, "subset.woff2")
        subprocess.run(
            [sys.executable, "-m", "fontTools.subset", args.source,
             f"--glyphs-file={glyphs_file}",
             "--text=abcdefghijklmnopqrstuvwxyz0123456789_ ",
             "--layout-features=*", "--no-layout-closure",
             "--glyph-names", "--flavor=woff2",
             f"--output-file={subset}"],
            check=True,
        )
        subprocess.run(
            [sys.executable, "-m", "fontTools.varLib.instancer", subset,
             "wght=400", "GRAD=0", "opsz=24", "-o", args.out],
            check=True,
        )
    print(f"{args.out}: {os.path.getsize(args.out)} bytes "
          f"(source {os.path.getsize(args.source)})")


if __name__ == "__main__":
    main()
