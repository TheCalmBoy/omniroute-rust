#!/usr/bin/env bash
set -euo pipefail

workspace="$(pwd)"

# Host-danger guard: these scripts run pacman -Syu, useradd and
# pacman -U. They are written for a disposable archlinux container;
# refuse to run them on a real host unless explicitly overridden.
if [[ ! -e /.dockerenv && ! -e /run/.containerenv && "${OMNIROUTE_ALLOW_HOST_PACKAGE_BUILD:-}" != "1" ]]; then
  echo "refusing to run package build outside a container (set OMNIROUTE_ALLOW_HOST_PACKAGE_BUILD=1 to override)" >&2
  exit 1
fi
pkgrel="${OMNIROUTE_PKGREL:-1}"
[[ "$pkgrel" =~ ^[1-9][0-9]*(\.[0-9]+)?$ ]] || { echo "invalid OMNIROUTE_PKGREL: $pkgrel" >&2; exit 1; }
pkgver="${OMNIROUTE_PKGVER:?OMNIROUTE_PKGVER is required}"
# pkgver flows into sed replacements, filenames and the PKGBUILD:
# a non-semver value is injection, not a version.
[[ "$pkgver" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "invalid OMNIROUTE_PKGVER: $pkgver" >&2; exit 1; }
bin_sha256="${OMNIROUTE_BIN_SHA256:?OMNIROUTE_BIN_SHA256 is required}"
[[ "$bin_sha256" =~ ^[0-9a-f]{64}$ ]] || { echo "invalid OMNIROUTE_BIN_SHA256" >&2; exit 1; }
bin_source="${OMNIROUTE_BIN_SOURCE:?OMNIROUTE_BIN_SOURCE is required}"
arch_dir="$workspace/dist/arch"

# The archlinux container image sets NoExtract for usr/share/doc/*
# (and man pages), so pacman would silently skip extracting the
# SBOM/README this script later compares at their installed paths
# — the file is in the package and in pacman -Ql, just never on
# disk (CI run 51970530258). A real user system has no such
# NoExtract; strip it so the container install matches one.
sed -i '/^NoExtract/d' /etc/pacman.conf
pacman -Syu --noconfirm --needed namcap python
mkdir -p "$arch_dir"
# Fresh artifacts only: a stale package from a previous run must
# never be collected as this run's output.
rm -f "$arch_dir"/*.pkg.tar.zst
sed -e "s/@PKGVER@/$pkgver/g" \
    -e "s/@PKGREL@/$pkgrel/g" \
    -e "s/@SHA256@/$bin_sha256/g" \
    "$workspace/packaging/arch/PKGBUILD.in" > "$arch_dir/PKGBUILD"
# makepkg embeds the install= scriptlet from beside the PKGBUILD.
cp "$workspace/packaging/arch/omniroute-rust.install" "$arch_dir/"

if ! id builder >/dev/null 2>&1; then
  useradd --create-home builder
fi
chown -R builder:builder "$arch_dir"
runuser -u builder -- bash -c 'cd "$1" && env HOME=/home/builder OMNIROUTE_BIN_SOURCE="$2" makepkg --noconfirm --cleanbuild --log' _ "$arch_dir" "$bin_source"

pkgfile="$(find "$arch_dir" -maxdepth 1 -type f -name '*.pkg.tar.zst' -print -quit)"
test -n "$pkgfile"
# Exactly one package (see build-gui-package.sh).
[[ "$(find "$arch_dir" -maxdepth 1 -type f -name '*.pkg.tar.zst' | wc -l)" == "1" ]]
# Exactly one provides line and it is the exact pin: an extra
# provided version beside it would let a mismatched GUI install.
provides_lines="$(bsdtar -xOf "$pkgfile" .PKGINFO | grep -c '^provides = ' || true)"
[[ "$provides_lines" == "1" ]]
bsdtar -xOf "$pkgfile" .PKGINFO | grep -Fx "provides = omniroute=$pkgver-$pkgrel"
# namcap exits 0 even when it reports errors; gate on its output.
namcap_out="$(namcap "$arch_dir/PKGBUILD" "$pkgfile" || true)"
printf '%s\n' "$namcap_out"
if grep -q ' E: ' <<<"$namcap_out"; then
  echo "namcap reported errors" >&2
  exit 1
fi
runuser -u builder -- bash -c 'cd "$1" && unset OMNIROUTE_BIN_SOURCE && makepkg --printsrcinfo > .SRCINFO' _ "$arch_dir"
pacman -U --noconfirm "$pkgfile"
# Smoke: the binary must identify its exact build (version+commit),
# and the shipped unit must parse under the distro systemd.
omniroute --version | grep -E "^omniroute [0-9]+\.[0-9]+\.[0-9]+\+.+\.pkgrel${pkgrel}$"
systemd-analyze verify /usr/lib/systemd/user/omniroute-rust.service
test -f /usr/share/user-tmpfiles.d/omniroute-rust.conf
# The user instance must actually see it (it never searches /usr/lib).
systemd-tmpfiles --user --cat-config | grep -q omniroute-rust
test -f /usr/share/licenses/omniroute-rust-bin/THIRD-PARTY-NOTICES.md
# Metadata contract: the SBOM must be in the built package's file
# list (pacman -Ql), not just present somewhere in the build tree.
pacman -Ql omniroute-rust-bin | grep -q "usr/share/doc/omniroute-rust-bin/omniroute-rust-${pkgver}.cdx.json"
# Installed SBOM must be byte-identical to the release SBOM in
# the tarball root, and regenerate exactly from Cargo.lock.
cmp "/usr/share/doc/omniroute-rust-bin/omniroute-rust-${pkgver}.cdx.json" \
  "$workspace/dist/root/omniroute-rust-${pkgver}.cdx.json"
python3 "$workspace/tools/verify_sbom_content.py" \
  "/usr/share/doc/omniroute-rust-bin/omniroute-rust-${pkgver}.cdx.json" \
  --name omniroute-rust --version "$pkgver" \
  --lock "$workspace/Cargo.lock" \
  --vendored-dir "$workspace/src/server/dashboard_assets/vendor" \
  --font-file "$workspace/src/server/dashboard_assets/fonts/material-symbols-outlined.woff2" \
  --pkgbuild "$workspace/packaging/arch/PKGBUILD.in"
