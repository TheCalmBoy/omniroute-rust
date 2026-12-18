# OmniRoute GUI (Tauri)

Desktop shell replacing `electron/`: window + tray + gateway supervisor +
autostart, using the OS webview (WebKitGTK on Linux). The gateway stays a
separate process — the shell spawns `omniroute serve --no-open`, waits for
`/healthz`, and loads the embedded dashboard from `127.0.0.1:20128`. A
healthy gateway already running (e.g. the systemd user service) is reused
and never killed by the shell.

## Run (dev)

```sh
cargo build --release            # gateway, repo root
cd src-tauri && cargo run --release
```

Gateway binary lookup: `$OMNIROUTE_BINARY`, next to the shell executable,
`/usr/bin/omniroute`, then `PATH`. Port: `$OMNIROUTE_PORT` / `$PORT`,
default 20128. `--hidden` starts straight to tray (autostart uses it).

## Install (Arch)

```sh
cd packaging/arch/gui && makepkg -si
```

Depends on `omniroute-rust-bin` for the gateway, `webkit2gtk-4.1`, `gtk3`,
`libayatana-appindicator` (tray). CI also builds `omniroute-rust-gui`
alongside the gateway package on version tags / manual workflow runs and
attaches it to the GitHub release when the GUI build succeeds.

## Behaviour

- Close window hides to tray; tray Quit stops a shell-spawned gateway
  (SIGTERM, grace, SIGKILL) and exits.
- Crash restart with backoff (1/2/5/15s), max 5 in 5 minutes, then stops
  with the tray status saying so — Electron restarted unbounded.
- Single instance: second launch focuses the existing window.
- External links open in the system browser; the dashboard webview gets
  no native permissions (`capabilities/default.json` is splash-only).
- Version must match the gateway `Cargo.toml`; CI checks.

Not yet: updater, Windows/macOS packaging/signing, health-identity check
(shell trusts any 200 on `/healthz` — eris contract ask), WebKitGTK QA
pass over the dashboard in the real shell. Electron stays until that QA
passes in a packaged build.
