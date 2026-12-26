#!/usr/bin/env bash
# Exact-pin pair *install* proof, run inside a disposable
# archlinux container by the publish gate (and workflow_dispatch).
#
# Metadata (verify_package_pair.py) cannot prove pacman accepts
# the pair, so this script makes pacman itself prove it:
#   1. GUI alone must fail (exact omniroute=<ver>-<rel> unmet).
#   2. GUI + a mismatched-rel gateway must fail the same way.
#   3. Gateway+GUI together, `pacman -U` with NO -dd, must
#      install, resolving system depends from the sync repos.
#   4. Moving only the gateway (dummy rel+1) must fail.
#   5. Removing only the gateway must fail; removing the GUI
#      must succeed (gateway-only is supported) and the GUI
#      must reinstall alone against the installed exact gateway.
#   6. A dummy pair at rel+1 installs together (pair upgrade),
#      then the real pair reinstalls over it (pair downgrade).
# Dummy packages prove dependency mechanics only; the real
# binaries are smoke-tested at step 3 and after step 6.
#
# Usage (in container): prove_package_pair_install.sh \
#   <gateway.pkg.tar.zst> <gui.pkg.tar.zst> [sbom-dir]
set -euo pipefail

if [[ ! -e /.dockerenv && ! -e /run/.containerenv && "${OMNIROUTE_ALLOW_HOST_PACKAGE_BUILD:-}" != "1" ]]; then
  echo "refusing to run pair install proof outside a container" >&2
  exit 1
fi
gateway_pkg="$(readlink -f "$1")"
gui_pkg="$(readlink -f "$2")"
sbom_dir="${3:-$(dirname "$gateway_pkg")}"
repo_root="$(cd "$(dirname "$0")/.." && pwd)"

pkg_field() { # <pkgfile> <field>
  bsdtar -xOf "$1" .PKGINFO | sed -n "s/^$2 = //p" | head -n 1
}
gateway_name="$(pkg_field "$gateway_pkg" pkgname)"
full_version="$(pkg_field "$gateway_pkg" pkgver)"
pkgver="${full_version%-*}"
pkgrel="${full_version##*-}"
exact="omniroute=$full_version"
# Dummy rel: last numeric component + 1 (31 -> 32, 31.1 -> 31.2).
dummy_rel="$(awk -F. '{ $NF = $NF + 1; OFS = "."; print }' <<<"$pkgrel")"
dummy_version="$pkgver-$dummy_rel"
echo "pair proof: $gateway_name + omniroute-rust-gui at $full_version (dummy $dummy_version)"

expect_fail() { # <label> <command...>
  local label="$1"; shift
  local out
  if out="$("$@" 2>&1)"; then
    echo "FAIL: $label unexpectedly succeeded" >&2
    printf '%s\n' "$out" >&2
    exit 1
  fi
  if ! grep -qF "$exact" <<<"$out"; then
    echo "FAIL: $label failed without naming $exact" >&2
    printf '%s\n' "$out" >&2
    exit 1
  fi
  echo "ok (refused): $label"
}

# Sync repos so system depends resolve from them, and get python
# for the SBOM content check. This is the install environment a
# user has; nothing is pre-installed to help the pair pass.
# The archlinux container image sets NoExtract for usr/share/doc/*,
# so pacman would silently skip extracting the installed SBOMs
# compared below (in the package and in pacman -Ql, never on
# disk). A real user system has no such NoExtract; strip it so
# the container install matches one.
sed -i '/^NoExtract/d' /etc/pacman.conf
pacman -Syu --noconfirm --needed python

python3 "$repo_root/tools/verify_package_pair.py" \
  "$gateway_pkg" "$gui_pkg" "$sbom_dir" \
  --gateway-pkgbuild "$repo_root/packaging/arch/PKGBUILD.in" \
  --gui-pkgbuild "$repo_root/packaging/arch/gui/PKGBUILD" \
  --gateway-lock "$repo_root/Cargo.lock" \
  --gui-lock "$repo_root/src-tauri/Cargo.lock" \
  --vendored-dir "$repo_root/src/server/dashboard_assets/vendor" \
  --font-file "$repo_root/src/server/dashboard_assets/fonts/material-symbols-outlined.woff2"

# Dummy mismatched pair (dependency mechanics only).
dummy_dir="$(mktemp -d)"
mkdir -p "$dummy_dir/gateway" "$dummy_dir/gui"
# Dummy gateway carries the real package's channel name, so the
# pair-move proofs exercise the same pacman identity (a hardcoded
# -bin dummy would prove a different channel than the one shipped
# when the real gateway is omniroute-rust).
if [[ "$gateway_name" == "omniroute-rust-bin" ]]; then
  dummy_conflicts="'omniroute' 'omniroute-rust'"
else
  dummy_conflicts="'omniroute' 'omniroute-rust-bin'"
fi
cat > "$dummy_dir/gateway/PKGBUILD" <<EOF
pkgname=$gateway_name
pkgver=$pkgver
pkgrel=$dummy_rel
pkgdesc='dummy mismatched gateway for pair install proof'
arch=('x86_64')
license=('MIT')
depends=('gcc-libs' 'glibc')
provides=("omniroute=\$pkgver-\$pkgrel")
conflicts=($dummy_conflicts)
package() { install -Dm644 /dev/null "\$pkgdir/usr/share/doc/\$pkgname/dummy"; }
EOF
cat > "$dummy_dir/gui/PKGBUILD" <<EOF
pkgname=omniroute-rust-gui
pkgver=$pkgver
pkgrel=$dummy_rel
pkgdesc='dummy mismatched gui for pair install proof'
arch=('x86_64')
license=('MIT')
depends=('glibc' "omniroute=\$pkgver-\$pkgrel")
package() { install -Dm644 /dev/null "\$pkgdir/usr/share/doc/\$pkgname/dummy"; }
EOF
if ! id builder >/dev/null 2>&1; then
  useradd --create-home builder
fi
chown -R builder:builder "$dummy_dir"
for part in gateway gui; do
  runuser -u builder -- bash -c \
    'cd "$1" && env HOME=/home/builder makepkg --noconfirm --cleanbuild --nodeps' \
    _ "$dummy_dir/$part"
done
dummy_gateway="$(find "$dummy_dir/gateway" -maxdepth 1 -name '*.pkg.tar.zst' -print -quit)"
dummy_gui="$(find "$dummy_dir/gui" -maxdepth 1 -name '*.pkg.tar.zst' -print -quit)"
test -n "$dummy_gateway" && test -n "$dummy_gui"

expect_fail "GUI alone without its exact gateway" \
  pacman -U --noconfirm "$gui_pkg"
expect_fail "GUI with mismatched-rel gateway" \
  pacman -U --noconfirm "$dummy_gateway" "$gui_pkg"

# The proof itself: both packages, one transaction, no -dd.
pacman -U --noconfirm "$gateway_pkg" "$gui_pkg"
[[ "$(pacman -Q "$gateway_name")" == "$gateway_name $full_version" ]]
[[ "$(pacman -Q omniroute-rust-gui)" == "omniroute-rust-gui $full_version" ]]
omniroute --version | grep -E "^omniroute ${pkgver//./\\.}\+.+\.pkgrel${pkgrel}$"
omniroute-gui --version | grep -E "^omniroute-gui ${pkgver//./\\.}\+.+\.pkgrel${pkgrel}$"
# Installed SBOMs: byte-identical to the release SBOMs beside the
# packages (hash compare via cmp), and regenerating exactly from
# both lockfiles at their installed paths.
cmp "/usr/share/doc/$gateway_name/omniroute-rust-$pkgver.cdx.json" \
  "$sbom_dir/omniroute-rust-$pkgver.cdx.json"
cmp "/usr/share/doc/omniroute-rust-gui/omniroute-gui-$pkgver.cdx.json" \
  "$sbom_dir/omniroute-gui-$pkgver.cdx.json"
sha256sum "/usr/share/doc/$gateway_name/omniroute-rust-$pkgver.cdx.json" \
  "$sbom_dir/omniroute-rust-$pkgver.cdx.json" \
  "/usr/share/doc/omniroute-rust-gui/omniroute-gui-$pkgver.cdx.json" \
  "$sbom_dir/omniroute-gui-$pkgver.cdx.json"
python3 "$repo_root/tools/verify_sbom_content.py" \
  "/usr/share/doc/$gateway_name/omniroute-rust-$pkgver.cdx.json" \
  --name omniroute-rust --version "$pkgver" \
  --lock "$repo_root/Cargo.lock" \
  --vendored-dir "$repo_root/src/server/dashboard_assets/vendor" \
  --font-file "$repo_root/src/server/dashboard_assets/fonts/material-symbols-outlined.woff2" \
  --pkgbuild "$repo_root/packaging/arch/PKGBUILD.in"
python3 "$repo_root/tools/verify_sbom_content.py" \
  "/usr/share/doc/omniroute-rust-gui/omniroute-gui-$pkgver.cdx.json" \
  --name omniroute-gui --version "$pkgver" \
  --lock "$repo_root/src-tauri/Cargo.lock" \
  --pkgbuild "$repo_root/packaging/arch/gui/PKGBUILD"
echo "ok: pair installed together without -dd at $full_version"

expect_fail "single-gateway move to $dummy_version" \
  pacman -U --noconfirm "$dummy_gateway"
expect_fail "gateway removal under installed GUI" \
  pacman -R --noconfirm "$gateway_name"

# GUI-only removal/reinstall; gateway-only operation.
pacman -R --noconfirm omniroute-rust-gui
[[ "$(pacman -Q "$gateway_name")" == "$gateway_name $full_version" ]]
omniroute --version >/dev/null
pacman -U --noconfirm "$gui_pkg"
[[ "$(pacman -Q omniroute-rust-gui)" == "omniroute-rust-gui $full_version" ]]
echo "ok: gateway-only supported, GUI reinstalls against exact gateway"

# Pair moves together both ways.
pacman -U --noconfirm "$dummy_gateway" "$dummy_gui"
[[ "$(pacman -Q "$gateway_name")" == "$gateway_name $dummy_version" ]]
[[ "$(pacman -Q omniroute-rust-gui)" == "omniroute-rust-gui $dummy_version" ]]
pacman -U --noconfirm "$gateway_pkg" "$gui_pkg"
[[ "$(pacman -Q "$gateway_name")" == "$gateway_name $full_version" ]]
[[ "$(pacman -Q omniroute-rust-gui)" == "omniroute-rust-gui $full_version" ]]
omniroute --version >/dev/null
omniroute-gui --version >/dev/null
echo "ok: pair upgrade and pair downgrade move together"
echo "package pair install proof OK: $exact"
