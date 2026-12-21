//! OmniRoute desktop shell (Tauri v2, Arch-first).
//!
//! The gateway stays a separate process: this shell only owns the window,
//! the tray icon, autostart, and supervising `omniroute serve`. The
//! dashboard is the gateway's embedded UI loaded from 127.0.0.1 — zero
//! dashboard changes, and the headless/systemd path is untouched.
//!
//! Supervisor rules (Electron parity, with its unbounded restart fixed):
//! - reuse a gateway already on the port only if /healthz identifies it
//!   as omniroute-rust (catchup/TAURI-HEALTH-CONTRACT.md); a foreign 200
//!   is a tray warning — never load the dashboard from it, never kill it,
//!   and Quit never kills a gateway we did not spawn
//! - spawn `omniroute serve --port <port> --no-open` otherwise
//! - crash restart with backoff, max 5 restarts in 5 minutes, then stop
//! - a clean exit 0 of the spawned gateway is an intentional stop
//!   (dashboard Shutdown): latch stopped, no crash count, no respawn;
//!   tray "Restart server" clears the latch and revives it. Dashboard
//!   Restart re-execs in place (same PID), so the shell sees no exit.
//! - close window hides to tray; Quit from tray really quits

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

const DEFAULT_PORT: u16 = 20129;
/// Gateway version this shell was packaged with; a mismatch is a tray
/// warning, not a hard failure.
const EXPECTED_VERSION: &str = env!("CARGO_PKG_VERSION");
/// SIGTERM drain is up to 10 s by default
/// (OMNIROUTE_SHUTDOWN_GRACE_SECONDS, which we do not set when spawning),
/// plus flush margin, before SIGKILL.
const STOP_GRACE: Duration = Duration::from_secs(12);
const MAX_RESTARTS: usize = 5;
const RESTART_WINDOW: Duration = Duration::from_secs(300);

/// What the supervisor does when the spawned gateway exits.
/// `crashes_in_window` counts this exit when it is a crash.
#[derive(Debug, PartialEq)]
enum ExitAction {
    /// Exit 0: intentional stop, latch until tray Restart.
    CleanStop,
    RestartAfter(u64),
    CrashCap,
}

fn exit_action(clean: bool, crashes_in_window: usize) -> ExitAction {
    if clean {
        return ExitAction::CleanStop;
    }
    if crashes_in_window > MAX_RESTARTS {
        return ExitAction::CrashCap;
    }
    // Backoff: 1s, 2s, 5s, 15s, 15s.
    ExitAction::RestartAfter([1, 2, 5, 15, 15][crashes_in_window.saturating_sub(1).min(4)])
}

fn should_spawn(has_child: bool, capped: bool, stopped_cleanly: bool) -> bool {
    !has_child && !capped && !stopped_cleanly
}

fn port() -> u16 {
    for key in ["OMNIROUTE_PORT", "PORT"] {
        if let Ok(v) = std::env::var(key) {
            if let Ok(p) = v.trim().parse::<u16>() {
                // Port 0 binds an undiscoverable ephemeral port; the
                // shell would probe the wrong place forever.
                if p != 0 {
                    return p;
                }
            }
        }
    }
    DEFAULT_PORT
}

/// Locate the gateway binary: explicit override, next to this executable
/// (packaged layout), system path (Arch package), then PATH lookup.
fn gateway_binary() -> PathBuf {
    if let Ok(p) = std::env::var("OMNIROUTE_BINARY") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("omniroute");
            if sibling.exists() {
                return sibling;
            }
        }
    }
    let system = PathBuf::from("/usr/bin/omniroute");
    if system.exists() {
        return system;
    }
    PathBuf::from("omniroute")
}

/// What answered on the port. A bare 200 proves only that something
/// listens; the gateway identifies itself with x-omniroute-* headers.
enum Probe {
    Down,
    /// A 200 from something that is not omniroute-rust.
    Foreign,
    Ours {
        instance_id: Option<String>,
        version: Option<String>,
    },
}

/// Plain HTTP/1.0 probe — no HTTP client dependency for one health check.
fn probe(port: u16) -> Probe {
    let addr = format!("127.0.0.1:{port}");
    let Ok(sock) = addr.parse() else { return Probe::Down };
    let Ok(mut stream) = TcpStream::connect_timeout(&sock, Duration::from_millis(800)) else {
        return Probe::Down;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let req = format!(
        "GET /healthz HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return Probe::Down;
    }
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() >= 8192 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let mut lines = text.lines();
    let status_ok = lines
        .next()
        .map(|l| l.split_whitespace().nth(1) == Some("200"))
        .unwrap_or(false);
    if !status_ok {
        return Probe::Down;
    }
    let header = |name: &str| -> Option<String> {
        text.lines().skip(1).find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_string())
        })
    };
    if header("x-omniroute-service").as_deref() != Some("omniroute-rust") {
        return Probe::Foreign;
    }
    Probe::Ours {
        instance_id: header("x-omniroute-instance-id"),
        version: header("x-omniroute-version"),
    }
}

struct Inner {
    child: Option<Child>,
    owned: bool,
    /// instance_id of the gateway we spawned or adopted; a change means
    /// it restarted or was replaced, so re-adopt deliberately.
    instance_id: Option<String>,
    navigated: bool,
    restart_requested: bool,
    /// Latched by a clean exit 0; cleared by tray Restart or by a
    /// gateway answering on the port again.
    stopped_cleanly: bool,
    /// True while the answering gateway is one we adopted, not spawned.
    /// If it disappears (operator Shutdown), latch stopped instead of
    /// resurrecting a replacement over the intentional stop.
    adopted_external: bool,
    restarts: Vec<Instant>,
    status: String,
}

struct Supervisor {
    inner: Mutex<Inner>,
    quitting: AtomicBool,
    port: u16,
}

impl Supervisor {
    fn new(port: u16) -> Self {
        Self {
            inner: Mutex::new(Inner {
                child: None,
                owned: false,
                instance_id: None,
                navigated: false,
                restart_requested: false,
                stopped_cleanly: false,
                adopted_external: false,
                restarts: Vec::new(),
                status: "starting".into(),
            }),
            quitting: AtomicBool::new(false),
            port,
        }
    }

    fn set_status(&self, status: &str) {
        self.inner.lock().unwrap().status = status.to_string();
    }

    fn status(&self) -> String {
        self.inner.lock().unwrap().status.clone()
    }

    fn request_restart(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.restart_requested = true;
        inner.stopped_cleanly = false;
        inner.restarts.clear();
    }

    /// Stop the gateway only if we spawned it. SIGTERM, grace, SIGKILL.
    fn stop_owned(&self) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(mut child) = inner.child.take() {
            if inner.owned {
                let _ = Command::new("kill")
                    .arg("-TERM")
                    .arg(child.id().to_string())
                    .status();
                // Wait out the gateway's SIGTERM drain (>=12 s) before
                // SIGKILL, or we kill mid-drain and lose the final flush.
                // A clean exit 0 here is shell-initiated, not a crash:
                // stop_owned reaps the child itself, so the supervisor's
                // crash/backoff path never sees it.
                let deadline = Instant::now() + STOP_GRACE;
                while Instant::now() < deadline {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        inner.owned = false;
        inner.instance_id = None;
        inner.navigated = false;
    }

    fn spawn_gateway(&self) -> bool {
        let bin = gateway_binary();
        let mut cmd = Command::new(&bin);
        // Force loopback: a stray HOST=0.0.0.0 in the desktop session
        // or .env must not LAN-expose the GUI-spawned gateway. An
        // adopted external gateway keeps its operator-chosen bind.
        cmd.args(["serve", "--host", "127.0.0.1", "--port", &self.port.to_string(), "--no-open"])
            .env("PORT", self.port.to_string())
            .env("HOST", "127.0.0.1");
        // Pin the data dir like the systemd unit does. Inheriting the
        // desktop session unchecked let a generic DATA_DIR exported for
        // the TypeScript gateway redirect this gateway into the TS
        // install, providers and all. An explicit OMNIROUTE_DATA_DIR
        // is the operator's choice and is left alone.
        let data_dir = match std::env::var_os("OMNIROUTE_DATA_DIR") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => std::env::var_os("HOME").map(|home| {
                let dir = PathBuf::from(home).join(".omniroute-rust");
                cmd.env("OMNIROUTE_DATA_DIR", &dir);
                dir
            }),
        };
        // Pin cwd to the data dir like the systemd unit's
        // WorkingDirectory: inheriting the desktop cwd let a stray
        // ./.env there inject config (e.g. HOST=0.0.0.0) into the
        // GUI-spawned gateway. Create it first; spawn fails on a
        // missing cwd, and on a fresh install nothing else has.
        if let Some(dir) = &data_dir {
            let _ = std::fs::create_dir_all(dir);
            cmd.current_dir(dir);
        }
        match cmd
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
        {
            Ok(child) => {
                let mut inner = self.inner.lock().unwrap();
                inner.child = Some(child);
                inner.owned = true;
                inner.stopped_cleanly = false;
                inner.status = "starting".into();
                true
            }
            Err(e) => {
                eprintln!("[omniroute-gui] cannot spawn {}: {e}", bin.display());
                self.set_status("gateway binary not found");
                false
            }
        }
    }
}

/// Supervisor loop: keep a healthy gateway on the port, navigate the
/// window to the dashboard once it answers, restart on crash (capped).
fn supervise(app: tauri::AppHandle, sup: Arc<Supervisor>, status_item: MenuItem<tauri::Wry>) {
    let mut last_status = String::new();
    while !sup.quitting.load(Ordering::SeqCst) {
        // Manual restart from the tray.
        if sup.inner.lock().unwrap().restart_requested {
            sup.inner.lock().unwrap().restart_requested = false;
            sup.stop_owned();
        }

        // Reap an exited child. Exit 0 is an intentional stop
        // (dashboard Shutdown drains then exits 0): latch stopped
        // instead of counting a crash and respawning over the
        // operator's Shutdown. Tray Restart clears the latch.
        let exited_clean = {
            let mut inner = sup.inner.lock().unwrap();
            match inner.child.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => Some(status.success()),
                    _ => None,
                },
                None => None,
            }
        };
        if let Some(clean) = exited_clean {
            let action = {
                let mut inner = sup.inner.lock().unwrap();
                inner.child = None;
                inner.owned = false;
                inner.instance_id = None;
                inner.navigated = false;
                if clean {
                    inner.stopped_cleanly = true;
                    inner.status = "stopped — Restart server to start".into();
                    exit_action(true, 0)
                } else {
                    let now = Instant::now();
                    inner.restarts.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
                    inner.restarts.push(now);
                    exit_action(false, inner.restarts.len())
                }
            };
            match action {
                ExitAction::CleanStop => {}
                ExitAction::CrashCap => {
                    sup.set_status("gateway keeps crashing — stopped");
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
                ExitAction::RestartAfter(backoff) => {
                    sup.set_status("gateway crashed — restarting");
                    std::thread::sleep(Duration::from_secs(backoff));
                }
            }
        }

        let has_child = sup.inner.lock().unwrap().child.is_some();
        let probe = probe(sup.port);
        if let Probe::Foreign = probe {
            // Something else owns the port: warn, do not load the
            // dashboard from it, do not kill it, do not spawn over it.
            // If it replaced a gateway we owned, our child is gone or
            // will exit on its own; the reap path above handles that.
            let mut inner = sup.inner.lock().unwrap();
            inner.status = "port taken by another program — not OmniRoute".into();
            inner.navigated = false;
        } else if let Probe::Ours {
            instance_id,
            version,
        } = probe
        {
            let navigate = {
                let mut inner = sup.inner.lock().unwrap();
                // A gateway answering again (started externally)
                // supersedes a latched clean stop.
                inner.stopped_cleanly = false;
                if !has_child {
                    inner.owned = false; // external / systemd gateway
                    inner.adopted_external = true;
                }
                // Re-adopt deliberately when the instance changed
                // (restart or replacement): reload the dashboard.
                let changed = match (&inner.instance_id, &instance_id) {
                    (Some(old), Some(new)) => old != new,
                    _ => false,
                };
                if changed {
                    inner.navigated = false;
                    if !has_child {
                        inner.owned = false;
                    }
                }
                if instance_id.is_some() {
                    inner.instance_id = instance_id;
                }
                inner.status = match &version {
                    Some(v) if v != EXPECTED_VERSION => {
                        format!("running (gateway v{v}, shell expects v{EXPECTED_VERSION})")
                    }
                    _ if inner.owned => "running".into(),
                    _ => "running (external)".into(),
                };
                if inner.navigated {
                    false
                } else {
                    inner.navigated = true;
                    true
                }
            };
            if navigate {
                if let Some(win) = app.get_webview_window("main") {
                    let url = format!("http://127.0.0.1:{}/dashboard", sup.port);
                    if let Ok(url) = url.parse() {
                        let _ = win.navigate(url);
                    }
                }
            }
        } else if !has_child {
            {
                let mut inner = sup.inner.lock().unwrap();
                if inner.adopted_external && inner.instance_id.is_some() {
                    // Adopted gateway stopped answering: intentional
                    // stop until tray Restart, not a spawn trigger.
                    inner.adopted_external = false;
                    inner.instance_id = None;
                    inner.navigated = false;
                    inner.stopped_cleanly = true;
                    inner.status = "stopped — Restart server to start".into();
                }
            }
            // Nothing healthy and nothing spawned: start our own, unless
            // the restart cap or a latched clean stop says stay down.
            let spawn = {
                let mut inner = sup.inner.lock().unwrap();
                let now = Instant::now();
                inner.restarts.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
                should_spawn(
                    has_child,
                    inner.restarts.len() > MAX_RESTARTS,
                    inner.stopped_cleanly,
                )
            };
            if spawn && !sup.spawn_gateway() {
                std::thread::sleep(Duration::from_secs(5));
            }
        }

        let status = sup.status();
        if status != last_status {
            let _ = status_item.set_text(format!("Server: 127.0.0.1:{} · {status}", sup.port));
            last_status = status;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn show_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

fn main() {
    let hidden = std::env::args().any(|a| a == "--hidden");
    let sup = Arc::new(Supervisor::new(port()));
    let sup_setup = sup.clone();
    let sup_quit = sup.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_window(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ))
        .setup(move |app| {
            let port = sup_setup.port;
            let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("OmniRoute")
                .inner_size(1280.0, 840.0)
                .min_inner_size(900.0, 600.0)
                .background_color(tauri::window::Color(20, 18, 16, 255))
                .visible(!hidden)
                .on_navigation(move |url| {
                    // Dashboard + splash stay in-window; everything else
                    // goes to the system browser.
                    let host = url.host_str().unwrap_or("");
                    if (url.scheme() == "http" && (host == "127.0.0.1" || host == "localhost")
                        && url.port() == Some(port))
                        || url.scheme() == "tauri"
                    {
                        true
                    } else if url.scheme() == "https" || url.scheme() == "http" {
                        let _ = Command::new("xdg-open").arg(url.as_str()).spawn();
                        false
                    } else {
                        false
                    }
                })
                .build()?;

            // Close hides to tray; Quit (tray) really quits.
            let sup_close = sup_setup.clone();
            let win_close = win.clone();
            win.on_window_event(move |event| {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    if !sup_close.quitting.load(Ordering::SeqCst) {
                        api.prevent_close();
                        let _ = win_close.hide();
                    }
                }
            });

            // Tray menu.
            let status_item = MenuItem::with_id(
                app,
                "status",
                format!("Server: 127.0.0.1:{port} · starting"),
                false,
                None::<&str>,
            )?;
            let open_item = MenuItem::with_id(app, "open", "Open dashboard", true, None::<&str>)?;
            let restart_item =
                MenuItem::with_id(app, "restart", "Restart server", true, None::<&str>)?;
            let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);
            let autostart_item = CheckMenuItem::with_id(
                app,
                "autostart",
                "Start at login",
                true,
                autostart_on,
                None::<&str>,
            )?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &open_item,
                    &status_item,
                    &PredefinedMenuItem::separator(app)?,
                    &restart_item,
                    &autostart_item,
                    &PredefinedMenuItem::separator(app)?,
                    &quit_item,
                ],
            )?;

            let sup_tray = sup_setup.clone();
            let autostart_item_tray = autostart_item.clone();
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("OmniRoute")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(move |app, event| match event.id().as_ref() {
                    "open" => show_window(app),
                    "restart" => sup_tray.request_restart(),
                    "autostart" => {
                        let launcher = app.autolaunch();
                        let now_on = launcher.is_enabled().unwrap_or(false);
                        let _ = if now_on {
                            launcher.disable()
                        } else {
                            launcher.enable()
                        };
                        let _ = autostart_item_tray.set_checked(!now_on);
                    }
                    "quit" => {
                        sup_tray.quitting.store(true, Ordering::SeqCst);
                        sup_tray.stop_owned();
                        app.exit(0);
                    }
                    _ => {}
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;

            let app_handle = app.handle().clone();
            std::thread::spawn(move || supervise(app_handle, sup_setup, status_item));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error building OmniRoute GUI")
        .run(move |_app, event| {
            if let tauri::RunEvent::ExitRequested { .. } = event {
                sup_quit.quitting.store(true, Ordering::SeqCst);
                sup_quit.stop_owned();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_exit_latches_regardless_of_crash_history() {
        assert_eq!(exit_action(true, 0), ExitAction::CleanStop);
        assert_eq!(exit_action(true, MAX_RESTARTS + 1), ExitAction::CleanStop);
    }

    #[test]
    fn crash_exit_backs_off_then_caps() {
        assert_eq!(exit_action(false, 1), ExitAction::RestartAfter(1));
        assert_eq!(exit_action(false, 2), ExitAction::RestartAfter(2));
        assert_eq!(exit_action(false, 5), ExitAction::RestartAfter(15));
        assert_eq!(exit_action(false, MAX_RESTARTS + 1), ExitAction::CrashCap);
    }

    #[test]
    fn latched_clean_stop_blocks_spawn_until_restart() {
        assert!(should_spawn(false, false, false));
        assert!(!should_spawn(false, false, true));
        assert!(!should_spawn(true, false, false));
        assert!(!should_spawn(false, true, false));
    }
}
