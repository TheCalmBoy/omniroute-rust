#!/usr/bin/env bash
# Build the Arch GUI package (omniroute-rust-gui) inside an archlinux
# container, mirroring build-package.sh for the gateway -bin package.
# Runs from the workspace root (/work in CI). The gateway package is a
# runtime dependency only, so the shell builds without it; makepkg runs
# with --nodeps and pacman resolves depends at install time.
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
[[ "$pkgrel" =~ ^[0-9]+(\.[0-9]+)?$ ]] || { echo "invalid OMNIROUTE_PKGREL: $pkgrel" >&2; exit 1; }
pkgver="${OMNIROUTE_PKGVER:?OMNIROUTE_PKGVER is required}"
# Exact-build identity for omniroute-gui --version (src-tauri/build.rs):
# CI passes the full sha; the gateway prints 12 chars, match it.
if [[ -n "${OMNIROUTE_BUILD_ID:-}" ]]; then
  OMNIROUTE_BUILD_ID="${OMNIROUTE_BUILD_ID:0:12}"
  export OMNIROUTE_BUILD_ID
fi
gui_dir="$workspace/dist/arch-gui"

pacman -Syu --noconfirm --needed \
  namcap rust cargo webkit2gtk-4.1 gtk3 libayatana-appindicator
mkdir -p "$gui_dir"
# Fresh artifacts only: a stale package from a previous run must
# never be collected as this run's output.
rm -f "$gui_dir"/*.pkg.tar.zst
sed -e "s/^pkgver=.*/pkgver=$pkgver/" \
    -e "s/^pkgrel=.*/pkgrel=$pkgrel/" \
    "$workspace/packaging/arch/gui/PKGBUILD" > "$gui_dir/PKGBUILD"
cp "$workspace/packaging/arch/gui/omniroute-rust-gui.install" "$gui_dir/"

if ! id builder >/dev/null 2>&1; then
  useradd --create-home builder
fi
# makepkg builds in the checkout (src-tauri/target), so the builder user
# needs write access there in the disposable CI checkout.
chown -R builder:builder "$gui_dir" "$workspace/src-tauri"
runuser -u builder -- bash -c \
  'cd "$1" && env HOME=/home/builder OMNIROUTE_REPO_ROOT="$2" OMNIROUTE_BUILD_ID="${OMNIROUTE_BUILD_ID:-}" OMNIROUTE_PKGREL="$3" makepkg --noconfirm --cleanbuild --log --nodeps' \
  _ "$gui_dir" "$workspace" "$pkgrel"

pkgfile="$(find "$gui_dir" -maxdepth 1 -type f -name '*.pkg.tar.zst' -print -quit)"
test -n "$pkgfile"
bsdtar -xOf "$pkgfile" .PKGINFO | grep -Fx "depend = omniroute=$pkgver-$pkgrel"
# namcap exits 0 even when it reports errors; gate on its output.
namcap_out="$(namcap "$gui_dir/PKGBUILD" "$pkgfile" || true)"
printf '%s\n' "$namcap_out"
if grep -q ' E: ' <<<"$namcap_out"; then
  echo "namcap reported errors" >&2
  exit 1
fi
runuser -u builder -- bash -c 'cd "$1" && makepkg --printsrcinfo > .SRCINFO' _ "$gui_dir"
# Install smoke test: -dd because omniroute-rust-bin is not in the
# official repos; the release attaches both packages together.
pacman -U --noconfirm -dd "$pkgfile"
test -x /usr/bin/omniroute-gui
# The shell must identify its exact build (version+commit, parity
# with the gateway) without launching the GUI.
omniroute-gui --version | grep -E "^omniroute-gui [0-9]+\.[0-9]+\.[0-9]+\+.+\.pkgrel${pkgrel}$"
test -f /usr/share/applications/omniroute-gui.desktop
# The icon is a 512x512 PNG; it must land in the 512x512 slot.
test -f /usr/share/icons/hicolor/512x512/apps/omniroute-gui.png
test -f /usr/share/licenses/omniroute-rust-gui/THIRD-PARTY-NOTICES.md
# Metadata contract: the SBOM must be in the built package's file
# list (pacman -Ql), not just present somewhere in the build tree.
pacman -Ql omniroute-rust-gui | grep -q "usr/share/doc/omniroute-rust-gui/omniroute-gui-${pkgver}.cdx.json"
test -s "/usr/share/doc/omniroute-rust-gui/omniroute-gui-${pkgver}.cdx.json"
chmod -R a+rX "$gui_dir"
