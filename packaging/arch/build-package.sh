#!/usr/bin/env bash
set -euo pipefail

workspace="$(pwd)"
pkgver="${OMNIROUTE_PKGVER:?OMNIROUTE_PKGVER is required}"
bin_sha256="${OMNIROUTE_BIN_SHA256:?OMNIROUTE_BIN_SHA256 is required}"
bin_source="${OMNIROUTE_BIN_SOURCE:?OMNIROUTE_BIN_SOURCE is required}"
arch_dir="$workspace/dist/arch"

pacman -Syu --noconfirm --needed namcap
mkdir -p "$arch_dir"
sed -e "s/@PKGVER@/$pkgver/g" \
    -e "s/@SHA256@/$bin_sha256/g" \
    "$workspace/packaging/arch/PKGBUILD.in" > "$arch_dir/PKGBUILD"

if ! id builder >/dev/null 2>&1; then
  useradd --create-home builder
fi
chown -R builder:builder "$arch_dir"
runuser -u builder -- bash -c 'cd "$1" && env HOME=/home/builder OMNIROUTE_BIN_SOURCE="$2" makepkg --noconfirm --cleanbuild --log' _ "$arch_dir" "$bin_source"

pkgfile="$(find "$arch_dir" -maxdepth 1 -type f -name '*.pkg.tar.zst' -print -quit)"
test -n "$pkgfile"
namcap "$arch_dir/PKGBUILD" "$pkgfile"
runuser -u builder -- bash -c 'cd "$1" && unset OMNIROUTE_BIN_SOURCE && makepkg --printsrcinfo > .SRCINFO' _ "$arch_dir"
pacman -U --noconfirm "$pkgfile"
omniroute --version
