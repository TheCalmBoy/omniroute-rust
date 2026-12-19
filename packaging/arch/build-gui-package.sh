#!/usr/bin/env bash
# Build the Arch GUI package (omniroute-rust-gui) inside an archlinux
# container, mirroring build-package.sh for the gateway -bin package.
# Runs from the workspace root (/work in CI). The gateway package is a
# runtime dependency only, so the shell builds without it; makepkg runs
# with --nodeps and pacman resolves depends at install time.
set -euo pipefail

workspace="$(pwd)"
pkgver="${OMNIROUTE_PKGVER:?OMNIROUTE_PKGVER is required}"
gui_dir="$workspace/dist/arch-gui"

pacman -Syu --noconfirm --needed \
  namcap rust cargo webkit2gtk-4.1 gtk3 libayatana-appindicator
mkdir -p "$gui_dir"
sed -e "s/^pkgver=.*/pkgver=$pkgver/" \
    "$workspace/packaging/arch/gui/PKGBUILD" > "$gui_dir/PKGBUILD"

if ! id builder >/dev/null 2>&1; then
  useradd --create-home builder
fi
# makepkg builds in the checkout (src-tauri/target), so the builder user
# needs write access there in the disposable CI checkout.
chown -R builder:builder "$gui_dir" "$workspace/src-tauri"
runuser -u builder -- bash -c \
  'cd "$1" && env HOME=/home/builder OMNIROUTE_REPO_ROOT="$2" makepkg --noconfirm --cleanbuild --log --nodeps' \
  _ "$gui_dir" "$workspace"

pkgfile="$(find "$gui_dir" -maxdepth 1 -type f -name '*.pkg.tar.zst' -print -quit)"
test -n "$pkgfile"
namcap "$gui_dir/PKGBUILD" "$pkgfile"
runuser -u builder -- bash -c 'cd "$1" && makepkg --printsrcinfo > .SRCINFO' _ "$gui_dir"
# Install smoke test: -dd because omniroute-rust-bin is not in the
# official repos; the release attaches both packages together.
pacman -U --noconfirm -dd "$pkgfile"
test -x /usr/bin/omniroute-gui
test -f /usr/share/applications/omniroute-gui.desktop
chmod -R a+rX "$gui_dir"
