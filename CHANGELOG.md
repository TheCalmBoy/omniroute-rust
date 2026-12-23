# Changelog

User-facing changes, newest first. The gateway version stays `1.2.3`
while Arch package revisions (`1.2.3-N`) move; entries are grouped
under the package revision that first ships them. Revisions before
this file existed are recorded in the arch-binary-repo history and
GitHub releases, not reconstructed here.

## Unreleased (next package revision)

### Fixed

- English-only settings: a stored `ui.locale=zh` migrates to `en` at
  load and new non-`en` writes are rejected. Doctor/config no longer
  hang on FIFO state files, early SIGTERM drains instead of leaving
  a stale pidfile, abstract `NOTIFY_SOCKET` works, `HOME`-unset uses
  the passwd home instead of the cwd, and the tmpfiles entry lands
  in `/usr/share/user-tmpfiles.d` where the user instance reads it.
- Free-lane directory refresh dials the configured
  `OMNIROUTE_OPENCODE_FREE_URL` (not the static registry base), and
  a tier-priced model (`context_over_200k`) is never reported free.
- Release publish gate: both packages, both SBOMs, exact-pin pair
  install proof and checksum verification before a tagged release
  is created; SBOMs disclose vendored JS and system-library scope.
  No build-provenance/SBOM attestation is claimed.

- Arch metadata contract: the GUI exact-pins its gateway build
  (`omniroute=$pkgver-$pkgrel`, provided by both gateway channels),
  and the packaging scripts assert the built `.PKGINFO`
  provides/depends lines. Upgrading or downgrading either package
  requires moving the other to the same revision; scriptlets and
  docs now say so consistently.
- `--version` for both gateway and GUI names the package revision
  (`.pkgrelN`), `status` reports the running gateway build, and
  `/healthz` carries an `x-omniroute-build` header, so GUI/gateway
  skew within one version is detectable without pacman.
- `doctor` no longer counts an empty, all-disabled, or corrupt
  `api-keys.json` as inference auth, flags an exposed data directory
  as a failure, and flags unknown combo strategies; `combos` warns
  about them too. JSON `doctor`/`status` failures emit one JSON
  object, not a second error object on stderr.
- CLI flags are honoured or refused: `--base-url` works for
  `status` (and trailing slashes no longer break
  `models`/`providers`); a global flag a command does not consume
  exits 2 instead of being silently ignored. Sending the API key
  over plaintext HTTP to a non-loopback `--base-url` warns.
- The systemd user unit's stop timeout exceeds the maximum shutdown
  grace (70s vs 60s clamp) and the gateway answers the unit's
  watchdog, so a wedged gateway is restarted instead of hanging.
- Provider catalog: every registered provider appears under its
  canonical id (364 entries), alias rows carry `canonicalId`, the
  Antigravity OAuth row no longer claims API-key auth, and
  operator-supplied providers expose an example base URL instead of
  a raw placeholder as `baseUrl`.
- Docs/examples: operator-supplied count (14), catalog size, zh-CN
  key counts, `ANTIGRAVITY_CLI_VERSION`, and the example combo
  (retired Groq model, legacy strategy names) corrected to match
  the shipped code.

### Security

- CI dependency auditing no longer uses the `rustsec/audit-check`
  action: a pinned `cargo-audit` is built from the hash-verified
  upstream source tarball before checkout, run by absolute path
  outside the workspace with no workflow token, and audits both
  the gateway and Tauri lockfiles.
- Releases ship a CycloneDX SBOM per binary, generated from the
  committed `Cargo.lock` files and installed by both Arch packages
  under `/usr/share/doc/<package>/`. The SBOM is the
  lockfile-resolved set (a superset of the linked crates) and
  carries no license data, because the lockfile has none.
