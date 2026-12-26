# OmniRoute GUI (Tauri)

Desktop shell (Tauri; the legacy Electron shell was deleted 2026-12): window + tray + gateway supervisor +
autostart, using the OS webview (WebKitGTK on Linux). The gateway stays a
separate process — the shell spawns `omniroute serve --no-open`, waits for
`/healthz` to identify itself as omniroute-rust, and loads the embedded
dashboard from `127.0.0.1:20129`. A healthy gateway already running (e.g.
the systemd user service) is reused and never killed by the shell; a
foreign program on the port is a tray/splash warning — its page is never
loaded, it is never killed, and the shell does not spawn over it. That
covers any listener that does not identify as omniroute-rust: a non-200
reply, garbage, or silence after accepting the connection (only a
refused connection means "nothing listening, safe to spawn"). The
identity headers are unauthenticated: they stop accidental adoption of unrelated services, they do not stop a local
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
`--hidden` starts straight to tray (autostart uses it). `--version` /
`--help` answer without launching; any unknown flag or positional
argument is a usage error (exit 2), never a silent GUI launch.
`--version` prints `omniroute-gui <semver>+<build>` and appends
`.pkgrel<N>` when the packaging pipeline passes `OMNIROUTE_PKGREL` to
the build (the Arch packaging script must export it, like it already
does `OMNIROUTE_BUILD_ID`, for the pkgrel to appear).

## Install (Arch)

```sh
cd packaging/arch/gui && makepkg -si
```

Depends on the exact gateway build `omniroute=$pkgver-$pkgrel`
(either channel; shell and gateway ship as a matched pair and move
together on upgrade/downgrade), `webkit2gtk-4.1`, `gtk3`,
`libayatana-appindicator` (tray). CI also builds `omniroute-rust-gui`
alongside the gateway package on version tags / manual workflow runs and
attaches it to the GitHub release when the GUI build succeeds.

## Behaviour

- Close window destroys the window/webview to tray (the shell and
  gateway stay up; tray Open dashboard or a relaunch recreates the
  window and reloads the dashboard, so scroll/unsaved input in the
  old page are lost, while the session cookie survives in the
  pinned webview data dir and the window size/position/maximized
  state are restored from before the close, clamped onto a
  remaining display if that monitor is gone); tray Quit stops a
  shell-spawned gateway
  (SIGTERM, drain grace, SIGKILL) and exits. If the shell itself is
  killed, the gateway gets SIGTERM via `PR_SET_PDEATHSIG` (Linux).
- One failure budget for crashes, spawn failures and wedged starts:
  backoff 1/2/5/15s, max 5 restarts in 5 minutes, then stops with the
  tray status saying so. Tray Restart resets the budget. Restart on an
  adopted external gateway is disabled and labelled as such (the shell
  cannot restart a process it did not start); it re-enables once that
  gateway stops and the shell can spawn its own.
- Tray status, tooltip and (on Linux, where appindicator ignores
  tooltips) the short tray title word all reflect the gateway state;
  the splash shows the same status line plus a plain-language hint
  for the stopped latch, crash cap, foreign port owner and wedged
  states instead of a static "Starting gateway…" forever. A dead
  dashboard in those states is replaced by the splash.
- A spawned gateway that never answers is warned about at 30s and
  stopped at 90s (SIGTERM with a 5s grace cap, then SIGKILL) instead
  of leaving the splash up forever. Gateway
  stdout/stderr go to `~/.omniroute-rust/gui-gateway.log` (or
  `$OMNIROUTE_DATA_DIR/gui-gateway.log`), truncated past 5 MiB.
- The spawned gateway runs with cwd and data dir pinned to the data
  dir, loopback bind forced, and the shutdown grace pinned to the
  value the shell will wait out — a stray `DATA_DIR`, `HOST`, or a
  `.env` in the launch directory cannot redirect it.
- Single instance: second launch focuses the existing window, or
  recreates it if it was destroyed to tray.
- The webview data directory is pinned explicitly to the app local
  data dir, so cookies/localStorage (the dashboard's 7-day session
  cookie) persist across GUI restarts. Sessions are also server-side
  state: with an adopted/external gateway the login survives a GUI
  restart; with a shell-spawned gateway, Quit stops the gateway and
  its in-memory sessions die with it, so the next launch asks for the
  password again until the gateway persists sessions itself.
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

## Memory (tray-resident RSS)

Roxy cycle 4 reported ~340 MB shell RSS with the window hidden to
tray. That number is a report, not re-measured here, and RSS sums
double-count shared WebKitGTK libraries — measure PSS across
`omniroute-gui` plus its WebKit web/network processes before quoting
it. Close-to-tray now destroys the window/webview instead of hiding
it, so the WebKit processes and the loaded dashboard should leave
RAM while tray-resident, at the cost of dashboard state and a reload
on reopen; the gateway is a separate process and not part of that
figure. No PSS/RSS reduction is claimed until it is measured
before/after on a real desktop.

Not yet: updater, Windows/macOS packaging/signing, WebKitGTK QA pass
over the dashboard in the real shell.

Dependencies are exact-pinned in `Cargo.toml` to the committed
`Cargo.lock` versions; build and CI use `cargo --locked` (CI runs
`cargo test --locked`) so a floating resolve cannot silently change
the shell's dependency set.
