# OmniRoute GUI (Tauri)

Desktop shell (Tauri; the legacy Electron shell was deleted 2026-12): window + tray + gateway supervisor +
autostart, using the OS webview (WebKitGTK on Linux). The gateway stays a
separate process — the shell spawns `omniroute serve --no-open`, waits for
`/healthz` to identify itself as omniroute-rust, and loads the embedded
dashboard from `127.0.0.1:20129`. A healthy gateway already running (e.g.
the systemd user service) is reused and never killed by the shell; a
foreign program on the port is a tray warning — its page is never loaded
and it is never killed. The identity headers are unauthenticated: they
stop accidental adoption of unrelated services, they do not stop a local
process deliberately impersonating the gateway.

## Run (dev)

```sh
cargo build --release            # gateway, repo root
cd src-tauri && cargo run --release --locked
```

Gateway binary lookup: `$OMNIROUTE_BINARY`, next to the shell executable,
`/usr/bin/omniroute`, then `PATH`. Every candidate must be an executable
file; a bad override is a tray error, not a fallback to whatever `PATH`
resolves. Port: `$OMNIROUTE_PORT` / `$PORT`, default 20129; an invalid
value is reported in the tray and on stderr, not silently ignored.
`--hidden` starts straight to tray (autostart uses it).

## Install (Arch)

```sh
cd packaging/arch/gui && makepkg -si
```

Depends on `omniroute-rust-bin` at this version or newer (shell and
gateway ship as a pair; CI asserts the version sites match, and a
mismatched gateway is a tray warning), `webkit2gtk-4.1`, `gtk3`,
`libayatana-appindicator` (tray). CI also builds `omniroute-rust-gui`
alongside the gateway package on version tags / manual workflow runs and
attaches it to the GitHub release when the GUI build succeeds.

## Behaviour

- Close window hides to tray; tray Quit stops a shell-spawned gateway
  (SIGTERM, drain grace, SIGKILL) and exits. If the shell itself is
  killed, the gateway gets SIGTERM via `PR_SET_PDEATHSIG` (Linux).
- One failure budget for crashes, spawn failures and wedged starts:
  backoff 1/2/5/15s, max 5 restarts in 5 minutes, then stops with the
  tray status saying so. Tray Restart resets the budget. Restart on an
  adopted external gateway is labelled as such and does not spawn a
  second gateway over it.
- A spawned gateway that never answers is warned about at 30s and
  stopped at 90s instead of leaving the splash up forever. Gateway
  stdout/stderr go to `~/.omniroute-rust/gui-gateway.log` (or
  `$OMNIROUTE_DATA_DIR/gui-gateway.log`), truncated past 5 MiB.
- The spawned gateway runs with cwd and data dir pinned to the data
  dir, loopback bind forced, and the shutdown grace pinned to the
  value the shell will wait out — a stray `DATA_DIR`, `HOST`, or a
  `.env` in the launch directory cannot redirect it.
- Single instance: second launch focuses the existing window.
- External links — including `target=_blank` and `window.open` — open
  in the system browser (`xdg-open` on Linux); only the gateway origin
  and the splash load in-window, other schemes are denied, webview
  permission requests (camera/mic/location/notifications) are denied,
  and the dashboard gets no native permissions
  (`capabilities/default.json` grants none).
- Dashboard downloads (blob/data exports and gateway-origin files)
  land in `~/Downloads` without overwriting an existing file
  (`name (1).ext`); downloads from any other origin are denied.
- A tray failure (no StatusNotifier host) does not abort the app; the
  window and supervisor keep working and the failure is logged.
- Version must match the gateway `Cargo.toml`, `tauri.conf.json` and
  the GUI `PKGBUILD`; CI checks all four, including on gateway-only
  version bumps and in the release package job.

Not yet: updater, Windows/macOS packaging/signing, WebKitGTK QA pass
over the dashboard in the real shell.

Dependencies are exact-pinned in `Cargo.toml` to the committed
`Cargo.lock` versions; build and CI use `cargo --locked` (CI runs
`cargo test --locked`) so a floating resolve cannot silently change
the shell's dependency set.
