# Arch Linux binary package

On a version tag such as `v1.2.0`, the GitHub Actions test workflow first runs the full Rust suite. After it passes, the workflow builds the Linux binary on Ubuntu 22.04, packages that prebuilt binary with `makepkg` in an Arch Linux container, checks it with `namcap`, and attaches the package and checksums to the GitHub release.

The release also includes the versioned `PKGBUILD` and `.SRCINFO`. Download those files with the matching binary archive to build the `omniroute-rust-bin` package locally with `makepkg -si`, or install the prebuilt package with `sudo pacman -U omniroute-rust-bin-*.pkg.tar.zst`.

For a package build without publishing a release, run the workflow manually from the branch to test. GitHub Actions provides the `.pkg.tar.zst`, binary archive, and checksums as a 30-day workflow artifact. A versioned `PKGBUILD` and `.SRCINFO` are attached only to matching version-tag releases, where their download URL exists.

The package installs `/usr/bin/omniroute` and a user service unit at `/usr/lib/systemd/user/omniroute-rust.service`. The service stores user data under `~/.omniroute-rust`; it does not include credentials or create configuration files.
