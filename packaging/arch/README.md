# Arch Linux packages

Two channels ship the same gateway; pick one, do not mix them:

- **Binary repo** (what most installs use): `omniroute-rust` +
  `omniroute-rust-gui` from the project's `arch-binary-repo`, updated
  per build. Rollback retention there is **N-1 only**: the previous
  build stays downloadable, anything older is gone, so keep your
  pacman cache (`/var/cache/pacman/pkg`) if you want a deeper
  rollback. The GUI exact-pins its gateway build
  (`omniroute=$pkgver-$pkgrel`), so upgrading or downgrading either
  package requires moving the other to the same pkgver-pkgrel.
- **GitHub releases**: `omniroute-rust-bin` + `omniroute-rust-gui`
  attached to version tags, plus the Linux tarball. The two gateway
  packages conflict by name, so switching channels is a clean
  replacement. Both gateway packages provide the exact virtual
  `omniroute=$pkgver-$pkgrel` and both GUIs depend on that exact
  build, so either channel's GUI installs against either channel's
  gateway at the same pkgrel — and against no other build.

## Install from the binary repo

Verify the signing key by its **full fingerprint** before trusting it:

```
394F 275E 3772 D671 2500  9847 A8CB 77F6 A282 3A5A
```

Import and locally sign that key, add the repo with
`SigLevel = Required` (both packages and the repo database are
signed; `DatabaseOptional` buys nothing and leaves the database
unauthenticated), then:

```bash
sudo pacman -Syu omniroute-rust-gui   # pulls the gateway too
systemctl --user enable --now omniroute-rust
```

The unit creates `~/.omniroute-rust` (0700) on first start; no manual
`mkdir` is needed. Open <http://127.0.0.1:20129> and change the
dashboard password (`CHANGEME` until changed; it only logs in from
loopback). After every upgrade, restart the running gateway — it
keeps executing the old binary until you do:

```bash
systemctl --user restart omniroute-rust
omniroute --version   # shows version+commit.pkgrelN of the exact build
omniroute doctor      # post-install config/credentials checkup
```

Removing the package leaves `~/.omniroute-rust` (credentials,
history) in place and may leave a dangling enable symlink; the
package scriptlet prints both reminders.

The sandboxed unit hides your home directory except the data dir
(`ProtectHome=tmpfs` + bind). Dashboard import from a path elsewhere
in home (e.g. `~/.omniroute`) therefore cannot see it under the unit;
add a temporary drop-in with `BindReadOnlyPaths=%h/.omniroute` for
the import, then remove it. The GUI-spawned gateway is not sandboxed
that way.

## Release packages (this directory)

On a version tag such as `v1.2.0`, CI runs the full Rust suite, the
heavy-load perf gate, and the supply-chain audit; only then does it
build the Linux binary on **Ubuntu 24.04** (so the tarball needs
glibc ≥ 2.39 — it will not run on Ubuntu 22.04 or Debian 12), package
that prebuilt binary with `makepkg` in an Arch container, gate on
`namcap` errors, smoke-test the installed package (`--version` build
identity, unit verification), and attach the package and checksums to
the GitHub release. Windows/macOS are compile-checked in CI only; no
Windows/macOS artifacts are shipped.

The release also includes the versioned `PKGBUILD`, `.SRCINFO`, and
`.install` scriptlet. Download those with the matching binary archive
to build `omniroute-rust-bin` locally with `makepkg -si`, or install
the prebuilt package with `sudo pacman -U omniroute-rust-bin-*.pkg.tar.zst`.

For a package build without publishing a release, run the workflow
manually from the branch. GitHub Actions provides the
`.pkg.tar.zst`, binary archive, and checksums as a 30-day workflow
artifact (including the `PKGBUILD` assets, so their attestation
path is exercised before a tag). A versioned `PKGBUILD`/`.SRCINFO`
is attached only to matching version-tag releases, where its
download URL exists.

Both packages install a CycloneDX SBOM generated from their
`Cargo.lock` (`/usr/share/doc/<package>/omniroute-rust-<version>.cdx.json`
and `omniroute-gui-<version>.cdx.json`). The gateway SBOM also
carries the vendored dashboard JS and the embedded Material
Symbols subset font as hash-pinned components, and each SBOM's
scope names the full system-library list from its recipe's
`depends=()`. The packaging scripts assert the SBOM is in the
built package and content-verify it
(`tools/verify_sbom_content.py`) before anything is collected
as a release asset. The same SBOMs are attached to the GitHub
release, and CI attests build provenance for the packages,
tarball, SBOMs, `.sha256` files and `PKGBUILD` assets, plus an
SBOM attestation per package — verify naming the signer
workflow and tag, not just the repo:

```bash
gh attestation verify <asset> --repo TheCalmBoy/omniroute-rust \
  --signer-workflow TheCalmBoy/omniroute-rust/.github/workflows/ci.yml \
  --source-ref refs/tags/v<version> --deny-self-hosted-runners
```

The binary repo's pacman signing key (above) is separate from
these attestations; there is no keyring package yet. Packages
rebuilt in the binary repo are not attested by this repo's
workflow — attestations cover only the CI-built GitHub-release
assets. Before a release is created, the publish gate installs
the pair in an Arch container (`pacman -U` both packages, no
`-dd`, with mismatched/single-move/removal negatives and a pair
downgrade; `tools/prove_package_pair_install.sh`), verifies both
SBOM contents, every checksum, and every asset's provenance
plus each package's CycloneDX SBOM predicate content
(hash-equal to the release SBOM) against this workflow, tag
and commit. The uploaded asset list is exactly the verified
list; any extra file fails the publish gate. That is the publish gate; the merge
gate is the test/supply-chain CI on the PR.

The gateway package installs `/usr/bin/omniroute`, a user service unit
at `/usr/lib/systemd/user/omniroute-rust.service`, a
`/usr/share/user-tmpfiles.d/omniroute-rust.conf` entry that creates
`~/.omniroute-rust` (0700) at login (the unit also creates it on
start; `/usr/lib/user-tmpfiles.d` is never searched by the user
instance), and `LICENSE` + `THIRD-PARTY-NOTICES.md`. It does not
include credentials or create configuration files.
