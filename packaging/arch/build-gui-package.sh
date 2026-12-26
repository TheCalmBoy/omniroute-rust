#!/usr/bin/env bash
# Build the Arch GUI package (omniroute-rust-gui) inside an archlinux
# container, mirroring build-package.sh for the gateway -bin package.
# Runs from the workspace root (/work in CI). The gateway package is a
# runtime dependency only, so the shell builds without it; makepkg runs
# with --nodeps and pacman resolves depends at install time. The
# compiler is the pinned rustup toolchain from rust-toolchain.toml,
# never Arch's floating rust package. This script does NOT install
# the GUI (that would need -dd without its exact gateway); the
# pair install proof is tools/prove_package_pair_install.sh.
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
[[ "$pkgver" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "invalid OMNIROUTE_PKGVER: $pkgver" >&2; exit 1; }
# Exact-build identity for omniroute-gui --version (src-tauri/build.rs):
# CI passes the full sha; the gateway prints 12 chars, match it.
if [[ -n "${OMNIROUTE_BUILD_ID:-}" ]]; then
  OMNIROUTE_BUILD_ID="${OMNIROUTE_BUILD_ID:0:12}"
  export OMNIROUTE_BUILD_ID
fi
gui_dir="$workspace/dist/arch-gui"

# Toolchain pin: rust-toolchain.toml is the source of truth.
rust_toolchain="$(sed -n 's/^channel = "\([^"]*\)"/\1/p' "$workspace/rust-toolchain.toml" | head -n 1)"
[[ "$rust_toolchain" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "invalid toolchain pin: $rust_toolchain" >&2; exit 1; }
# Runtime depends are installed so the extracted shell binary can
# run its --version smoke; rustup (not floating rust/cargo) is
# the only compiler provider.
pacman -Syu --noconfirm --needed \
  namcap rustup webkit2gtk-4.1 gtk3 glib2 cairo gdk-pixbuf2 \
  libayatana-appindicator dbus libsoup3 hicolor-icon-theme python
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
# Install exactly the pinned toolchain for the builder, then
# forbid rustup from silently fetching anything else during
# makepkg (RUSTUP_AUTO_INSTALL=0): what builds is what was pinned.
runuser -u builder -- env HOME=/home/builder \
  rustup toolchain install "$rust_toolchain" --profile minimal --no-self-update
runuser -u builder -- env HOME=/home/builder RUSTUP_TOOLCHAIN="$rust_toolchain" \
  rustc --version | grep -q "^rustc $rust_toolchain "
runuser -u builder -- bash -c \
  'cd "$1" && env HOME=/home/builder RUSTUP_AUTO_INSTALL=0 OMNIROUTE_REPO_ROOT="$2" OMNIROUTE_BUILD_ID="${OMNIROUTE_BUILD_ID:-}" OMNIROUTE_PKGREL="$3" makepkg --noconfirm --cleanbuild --log --nodeps' \
  _ "$gui_dir" "$workspace" "$pkgrel"

pkgfile="$(find "$gui_dir" -maxdepth 1 -type f -name '*.pkg.tar.zst' -print -quit)"
test -n "$pkgfile"
# Exactly one package: a split -debug package beside the GUI
# would be silently ignored here and fail Collect later.
[[ "$(find "$gui_dir" -maxdepth 1 -type f -name '*.pkg.tar.zst' | wc -l)" == "1" ]]
# Exactly one omniroute depend line and it is the exact pin
# (a floor/second version beside it defeats the pair contract).
omniroute_depends="$(bsdtar -xOf "$pkgfile" .PKGINFO | grep -c '^depend = omniroute' || true)"
[[ "$omniroute_depends" == "1" ]]
bsdtar -xOf "$pkgfile" .PKGINFO | grep -Fx "depend = omniroute=$pkgver-$pkgrel"
# namcap exits 0 even when it reports errors; gate on its output.
namcap_out="$(namcap "$gui_dir/PKGBUILD" "$pkgfile" || true)"
printf '%s\n' "$namcap_out"
if grep -q ' E: ' <<<"$namcap_out"; then
  echo "namcap reported errors" >&2
  exit 1
fi
runuser -u builder -- bash -c 'cd "$1" && makepkg --printsrcinfo > .SRCINFO' _ "$gui_dir"
# No install smoke here: installing the GUI alone would need
# pacman -dd to skip its exact gateway pin, which proves nothing
# and hides breakage. Instead inspect the package file list
# (pacman -Qlp reads the package, installs nothing) and run the
# extracted binary. Real installation is proven with the pair by
# tools/prove_package_pair_install.sh in the publish gate.
pacman -Qlp "$pkgfile" > "$gui_dir/file-list.txt"
grep -qx "omniroute-rust-gui /usr/bin/omniroute-gui" "$gui_dir/file-list.txt"
grep -qx "omniroute-rust-gui /usr/share/applications/omniroute-gui.desktop" "$gui_dir/file-list.txt"
# The icon is a 512x512 PNG; it must land in the 512x512 slot.
grep -qx "omniroute-rust-gui /usr/share/icons/hicolor/512x512/apps/omniroute-gui.png" "$gui_dir/file-list.txt"
grep -qx "omniroute-rust-gui /usr/share/licenses/omniroute-rust-gui/THIRD-PARTY-NOTICES.md" "$gui_dir/file-list.txt"
# Metadata contract: the SBOM must be in the built package's file
# list, with the right content, not just present in the build tree.
grep -qx "omniroute-rust-gui /usr/share/doc/omniroute-rust-gui/omniroute-gui-${pkgver}.cdx.json" "$gui_dir/file-list.txt"
extract_dir="$(mktemp -d)"
bsdtar -xf "$pkgfile" -C "$extract_dir"
test -x "$extract_dir/usr/bin/omniroute-gui"
# The shell must identify its exact build (version+commit, parity
# with the gateway) without launching the GUI.
"$extract_dir/usr/bin/omniroute-gui" --version | grep -E "^omniroute-gui [0-9]+\.[0-9]+\.[0-9]+\+.+\.pkgrel${pkgrel}$"
# Packaged SBOM must be byte-identical to the generated release
# SBOM and regenerate exactly from src-tauri/Cargo.lock.
cmp "$extract_dir/usr/share/doc/omniroute-rust-gui/omniroute-gui-${pkgver}.cdx.json" \
  "$workspace/dist/sbom/omniroute-gui-${pkgver}.cdx.json"
python3 "$workspace/tools/verify_sbom_content.py" \
  "$extract_dir/usr/share/doc/omniroute-rust-gui/omniroute-gui-${pkgver}.cdx.json" \
  --name omniroute-gui --version "$pkgver" \
  --lock "$workspace/src-tauri/Cargo.lock" \
  --pkgbuild "$workspace/packaging/arch/gui/PKGBUILD"
rm -rf "$extract_dir"
chmod -R a+rX "$gui_dir"
