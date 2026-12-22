# Arch Linux packages

Two channels ship the same gateway; pick one, do not mix them:

- **Binary repo** (what most installs use): `omniroute-rust` +
  `omniroute-rust-gui` from the project's `arch-binary-repo`, updated
  per build. Rollback retention there is **N-1 only**: the previous
  build stays downloadable, anything older is gone, so keep your
  pacman cache (`/var/cache/pacman/pkg`) if you want a deeper
  rollback. Downgrading the gateway within a version does not require
  downgrading the GUI (its dependency floor is the version, not the
  exact package release).
- **GitHub releases**: `omniroute-rust-bin` + `omniroute-rust-gui`
  attached to version tags, plus the Linux tarball. The two gateway
  packages conflict by name, so switching channels is a clean
  replacement. Both gateway packages provide the versioned virtual
  `omniroute=$pkgver` and both GUIs depend on `omniroute>=$pkgver`, so
  either channel's GUI installs against either channel's gateway —
  mixing channels is no longer mutually uninstallable.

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
omniroute --version   # shows version+commit of the exact build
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
artifact. A versioned `PKGBUILD`/`.SRCINFO` is attached only to
matching version-tag releases, where its download URL exists.

The gateway package installs `/usr/bin/omniroute`, a user service unit
at `/usr/lib/systemd/user/omniroute-rust.service`, a user-tmpfiles.d
entry that creates `~/.omniroute-rust` (0700) at login (the unit also
creates it on start), and `LICENSE` + `THIRD-PARTY-NOTICES.md`. It
does not include credentials or create configuration files.
