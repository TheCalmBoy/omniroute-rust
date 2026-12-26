//! OmniRoute desktop shell (Tauri v2, Arch-first).
//!
//! The gateway stays a separate process: this shell only owns the window,
//! the tray icon, autostart, and supervising `omniroute serve`. The
//! dashboard is the gateway's embedded UI loaded from 127.0.0.1 — zero
//! dashboard changes, and the headless/systemd path is untouched.
//!
//! Supervisor rules (Electron parity, with its unbounded restart fixed):
//! - reuse a gateway already on the port only if /healthz identifies it
//!   as omniroute-rust (catchup/TAURI-HEALTH-CONTRACT.md); anything else
//!   listening there (any HTTP status, garbage, or silence after accept)
//!   is a foreign port owner: tray/splash warning, no spawn attempts
//!   over it, never load the dashboard from it, never kill it, and Quit
//!   never kills a gateway we did not spawn
//! - spawn `omniroute serve --port <port> --no-open` otherwise; the
//!   binary must be an executable file (override, sibling, /usr/bin,
//!   then PATH — empty PATH entries never mean the cwd)
//! - one failure budget for crashes, spawn failures and wedged starts:
//!   backoff, max 5 restarts in 5 minutes, then stop until tray Restart
//! - a spawned gateway that never answers is killed at the startup
//!   deadline instead of leaving the splash up forever; its stdout and
//!   stderr go to <data-dir>/gui-gateway.log for diagnosis
//! - a clean exit 0 of the spawned gateway is an intentional stop
//!   (dashboard Shutdown): latch stopped, no crash count, no respawn;
//!   tray "Restart server" clears the latch and revives it. Dashboard
//!   Restart re-execs in place (same PID), so the shell sees no exit.
//! - close window destroys the webview to tray (WebKit RAM freed,
//!   dashboard state lost; tray Open / relaunch recreates the window
//!   and reloads); Quit from tray really quits
//! - external links (including target=_blank / window.open) go to the
//!   system browser; only the gateway origin and the splash load
//!   in-window, and webview permission requests are denied

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent, PermissionResponse};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

const DEFAULT_PORT: u16 = 20129;
/// Gateway version this shell was packaged with; a mismatch is a tray
/// warning, not a hard failure.
const EXPECTED_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Semver + build identity, same shape as the gateway's `--version`.
const VERSION_LONG: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("OMNIROUTE_BUILD_ID"));
const MAX_RESTARTS: usize = 5;
const RESTART_WINDOW: Duration = Duration::from_secs(300);
/// A spawned gateway that has not answered /healthz by then is wedged
/// (alive but stuck), not merely slow: warn at 30 s, kill and count a
/// failure at 90 s so the failure budget eventually stops the loop.
const STARTUP_WARN: Duration = Duration::from_secs(30);
const STARTUP_DEADLINE: Duration = Duration::from_secs(90);
/// SIGTERM grace cap when stopping a wedged child: it is not answering
/// health checks, so waiting out the full drain grace (up to 62 s)
/// only delays the kill deadline and freezes the supervisor loop.
const WEDGED_KILL_GRACE: Duration = Duration::from_secs(5);
/// Bound on every other wait in the stop path: the kill(1) helper
/// and the reap after SIGKILL. A child stuck in uninterruptible
/// sleep does not die on SIGKILL until the kernel lets it, and an
/// unbounded wait there freezes tray Quit (which stops the gateway
/// synchronously before exiting) forever. Giving up is safe: the
/// SIGKILL is already delivered, and pdeathsig SIGTERMs the child
/// again when the shell exits.
const STOP_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
/// Total budget for one health probe, connect through header block.
/// A drip-feeding peer cannot stretch this: the write and read
/// timeouts are the remaining budget, recomputed before each.
const PROBE_DEADLINE: Duration = Duration::from_millis(1200);
/// Dashboard navigation that never finishes loading is retried.
const NAV_PENDING_TIMEOUT: Duration = Duration::from_secs(15);
/// Tray-hidden with a healthy spawned gateway, the /healthz probe
/// backs off to this interval. The supervisor tick itself stays
/// 500 ms, so tray Restart, child-exit reaping (crash restart),
/// window-show navigation and tray status sync keep their cadence;
/// only the TCP/HTTP probe is deferred.
const HIDDEN_HEALTHY_PROBE_INTERVAL: Duration = Duration::from_secs(5);
const GATEWAY_LOG_MAX: u64 = 5 * 1024 * 1024;

/// Command line: only --hidden/--version/--help exist. An unknown flag
/// is a usage error (exit 2), never a silent GUI launch — a typo'd
/// autostart or script invocation must fail where it was typed.
#[derive(Debug, PartialEq)]
enum CliAction {
    Run { hidden: bool },
    Version,
    Help,
}

fn parse_args(args: &[String]) -> Result<CliAction, String> {
    let (mut hidden, mut version, mut help) = (false, false, false);
    for arg in args {
        match arg.as_str() {
            "--hidden" => hidden = true,
            "--version" | "-V" => version = true,
            "--help" | "-h" => help = true,
            other => return Err(other.to_string()),
        }
    }
    Ok(if version {
        CliAction::Version
    } else if help {
        CliAction::Help
    } else {
        CliAction::Run { hidden }
    })
}

const USAGE: &str = "usage: omniroute-gui [--hidden] [--version] [--help]";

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

/// Parse one port value. Port 0 binds an undiscoverable ephemeral port;
/// the shell would probe the wrong place forever, so it is invalid here.
fn parse_port(raw: &str) -> Option<u16> {
    match raw.trim().parse::<u16>() {
        Ok(p) if p != 0 => Some(p),
        _ => None,
    }
}

/// OMNIROUTE_PORT wins over PORT; a set-but-invalid value is reported
/// (tray status + stderr) instead of silently falling back.
fn resolve_port(omni: Option<String>, generic: Option<String>) -> (u16, Option<String>) {
    for (key, value) in [("OMNIROUTE_PORT", omni), ("PORT", generic)] {
        if let Some(v) = value {
            if v.trim().is_empty() {
                continue;
            }
            return match parse_port(&v) {
                Some(p) => (p, None),
                None => (
                    DEFAULT_PORT,
                    Some(format!("invalid {key}={v:?} — using {DEFAULT_PORT}")),
                ),
            };
        }
    }
    (DEFAULT_PORT, None)
}

fn port() -> (u16, Option<String>) {
    resolve_port(
        std::env::var("OMNIROUTE_PORT").ok(),
        std::env::var("PORT").ok(),
    )
}

/// SIGTERM drain the gateway will use: OMNIROUTE_SHUTDOWN_GRACE_SECONDS
/// clamped like the gateway does (default 10, max 60), plus flush
/// margin. The shell pins this exact value into the child's environment
/// so a `.env` layer cannot make the gateway drain longer than the
/// shell waits before SIGKILL.
#[cfg_attr(not(unix), allow(dead_code))]
fn stop_grace(raw: Option<&str>) -> Duration {
    let secs = raw
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(10)
        .min(60);
    Duration::from_secs(secs + 2)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn search_path(name: &str, path_env: Option<&str>) -> Option<PathBuf> {
    for dir in path_env.unwrap_or("").split(':') {
        // An empty PATH entry means the cwd to execvp; never trust it.
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Locate the gateway binary: explicit override, next to this executable
/// (packaged layout), system path (Arch package), then PATH lookup.
/// Every candidate must be an executable file — a directory, a
/// non-executable file, or a dangling override is an error the tray
/// can show, not a spawn loop against whatever PATH resolves to.
fn gateway_binary_from(
    override_bin: Option<String>,
    exe_dir: Option<PathBuf>,
    system: &Path,
    path_env: Option<String>,
) -> Result<PathBuf, String> {
    if let Some(p) = override_bin.filter(|p| !p.trim().is_empty()) {
        let path = PathBuf::from(p.trim());
        if path.components().count() > 1 {
            return if is_executable_file(&path) {
                Ok(path)
            } else {
                Err(format!(
                    "OMNIROUTE_BINARY={} is not an executable file",
                    path.display()
                ))
            };
        }
        return search_path(p.trim(), path_env.as_deref()).ok_or_else(|| {
            format!("OMNIROUTE_BINARY={} not found as an executable on PATH", p.trim())
        });
    }
    if let Some(dir) = exe_dir {
        let sibling = dir.join("omniroute");
        if is_executable_file(&sibling) {
            return Ok(sibling);
        }
    }
    if is_executable_file(system) {
        return Ok(system.to_path_buf());
    }
    search_path("omniroute", path_env.as_deref()).ok_or_else(|| {
        "gateway binary not found (looked next to the shell, /usr/bin/omniroute, PATH)".into()
    })
}

fn gateway_binary() -> Result<PathBuf, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    gateway_binary_from(
        std::env::var("OMNIROUTE_BINARY").ok(),
        exe_dir,
        Path::new("/usr/bin/omniroute"),
        std::env::var("PATH").ok(),
    )
}

/// The data dir the spawned gateway will use: explicit
/// OMNIROUTE_DATA_DIR, else ~/.omniroute-rust (pinned into the child so
/// a generic DATA_DIR exported for the TypeScript gateway cannot
/// redirect this gateway into the TS install).
fn data_dir() -> PathBuf {
    let dir = if let Some(d) = std::env::var_os("OMNIROUTE_DATA_DIR").filter(|d| !d.is_empty()) {
        PathBuf::from(d)
    } else if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        PathBuf::from(home).join(".omniroute-rust")
    } else {
        std::env::temp_dir().join("omniroute-rust")
    };
    // A relative OMNIROUTE_DATA_DIR is relative to the shell's cwd.
    // Absolutize here: spawn_gateway pins the same value as the
    // child's cwd and OMNIROUTE_DATA_DIR, and a relative value would
    // resolve against that new cwd and double-nest (<dir>/<dir>).
    absolutize(&dir, std::env::current_dir().ok().as_deref())
}

fn absolutize(path: &Path, cwd: Option<&Path>) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    match cwd {
        Some(cwd) => cwd.join(path),
        None => path.to_path_buf(),
    }
}

fn gateway_log_path() -> PathBuf {
    data_dir().join("gui-gateway.log")
}

/// Open (append) the gateway log, truncating first if it grew past the
/// cap so a crash loop cannot fill the disk.
fn open_gateway_log() -> Option<std::fs::File> {
    let path = gateway_log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > GATEWAY_LOG_MAX {
        let _ = std::fs::write(&path, b"");
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| eprintln!("[omniroute-gui] cannot open {}: {e}", path.display()))
        .ok()
}

/// Where a URL may go. Only the gateway origin and the splash load
/// in-window; http(s)/mailto go to the system browser; everything else
/// (file:, javascript:, custom schemes) is denied outright.
#[derive(Debug, PartialEq)]
enum NavAction {
    InWindow,
    External,
    Deny,
}

fn classify_url(scheme: &str, host: Option<&str>, url_port: Option<u16>, gw_port: u16) -> NavAction {
    match scheme {
        "tauri" | "about" => NavAction::InWindow,
        "http" if matches!(host, Some("127.0.0.1") | Some("localhost")) && url_port == Some(gw_port) => {
            NavAction::InWindow
        }
        "http" | "https" | "mailto" => NavAction::External,
        _ => NavAction::Deny,
    }
}

/// Reap a child we no longer supervise on a detached thread.
/// Dropping a `Child` does not wait for it: on Unix the exited
/// process stays a zombie until the shell itself exits, so every
/// dropped spawn leaked one zombie for the shell's lifetime.
/// Waiting inline is not an option for fire-and-forget spawns
/// (an opener may outlive the click by minutes), so the wait
/// moves to a thread nobody joins; the handle is returned only
/// so tests can prove the wait really happens.
fn reap_in_background(
    mut child: Child,
) -> std::thread::JoinHandle<std::io::Result<std::process::ExitStatus>> {
    std::thread::spawn(move || child.wait())
}

/// The only form of a URL that may reach a log: scheme and host.
/// Path, query, fragment, userinfo and port can carry tokens,
/// and opaque schemes (`data:`/`blob:` downloads) carry the
/// payload itself, so they log as the scheme alone. Anything
/// without a recognisable scheme logs as `unknown:` rather than
/// echoing the input.
fn url_for_log(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once(':') else {
        return "unknown:".into();
    };
    let scheme_ok = !scheme.is_empty()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        && scheme.as_bytes()[0].is_ascii_alphabetic();
    if !scheme_ok {
        return "unknown:".into();
    }
    let Some(authority) = rest.strip_prefix("//") else {
        return format!("{scheme}:");
    };
    let authority = authority
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    // Strip userinfo, then the port (bracketed IPv6 keeps its
    // brackets, drops only a `:port` after them).
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(end) = host.strip_prefix('[').and_then(|h| h.find(']')) {
        &host[..end + 2]
    } else {
        host.split(':').next().unwrap_or_default()
    };
    if host.is_empty() {
        format!("{scheme}:")
    } else {
        format!("{scheme}://{host}")
    }
}

/// Open a URL in the system browser. Linux is the shipped platform;
/// the macOS/Windows arms keep the code honest if those builds ever
/// happen, they are not a productization claim.
fn open_external(url: &str) {
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    match cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        // Detached reaper: dropping the Child here left one zombie
        // per external click until the shell exited.
        Ok(child) => {
            let _ = reap_in_background(child);
        }
        Err(e) => eprintln!(
            "[omniroute-gui] cannot open {} in system browser: {e}",
            url_for_log(url)
        ),
    }
}

/// What answered on the port. A bare 200 proves only that something
/// listens; the gateway identifies itself with x-omniroute-* headers.
/// `Down` means only "connection refused" — nothing is listening, so
/// spawning is safe. Anything that accepted a connection but did not
/// identify as omniroute-rust (non-200, garbage, silence) is `Foreign`:
/// spawning over it just crash-loops on bind failure and misreports
/// the port owner as a crashing gateway.
#[derive(Debug, PartialEq)]
enum Probe {
    Down,
    /// Something listens, but it is not (answering as) omniroute-rust.
    Foreign,
    Ours {
        instance_id: Option<String>,
        version: Option<String>,
    },
}

/// Parse a /healthz response head. Only the header block counts (a
/// body line that looks like a header proves nothing), the service
/// header must match exactly once, and identity values must be plain
/// tokens. This is still unauthenticated identification — a local
/// squatter can forge it; see README. It stops accidental adoption of
/// unrelated services, it is not authentication.
fn parse_probe_response(raw: &[u8]) -> Probe {
    let text = String::from_utf8_lossy(raw);
    let head = match text.find("\r\n\r\n") {
        Some(i) => &text[..i],
        None => match text.find("\n\n") {
            Some(i) => &text[..i],
            None => &text[..],
        },
    };
    let mut lines = head.lines();
    // Any HTTP status other than an identified 200, and any non-HTTP
    // answer (including silence: empty input after a successful
    // connect), means the port has an owner that is not us.
    let status_ok = lines
        .next()
        .map(|l| {
            let mut parts = l.split_whitespace();
            matches!(parts.next(), Some(v) if v.starts_with("HTTP/"))
                && parts.next() == Some("200")
        })
        .unwrap_or(false);
    if !status_ok {
        return Probe::Foreign;
    }
    let mut service: Option<String> = None;
    let mut instance_id: Option<String> = None;
    let mut version: Option<String> = None;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let value = v.trim().to_string();
        let slot = if k.trim().eq_ignore_ascii_case("x-omniroute-service") {
            &mut service
        } else if k.trim().eq_ignore_ascii_case("x-omniroute-instance-id") {
            &mut instance_id
        } else if k.trim().eq_ignore_ascii_case("x-omniroute-version") {
            &mut version
        } else {
            continue;
        };
        // Duplicate identity headers with different values: forged or
        // proxied nonsense — treat as foreign, never guess.
        if slot.as_deref().is_some_and(|old| old != value) {
            return Probe::Foreign;
        }
        *slot = Some(value);
    }
    if service.as_deref() != Some("omniroute-rust") {
        return Probe::Foreign;
    }
    let token = |v: Option<String>| {
        v.filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        })
    };
    Probe::Ours {
        instance_id: token(instance_id),
        version: token(version),
    }
}

/// Write all of `bytes` within the probe's remaining budget.
/// Without a write timeout this was the one unbounded wait in the
/// probe: a peer that accepts but never reads (zero window, wedged
/// listener) could park `write_all` — and with it the supervisor
/// loop — past PROBE_DEADLINE forever, contradicting the end-to-end
/// bound. An expired budget or a failed timeout arm writes nothing
/// and fails closed; the caller reports the port as foreign.
fn write_within(stream: &mut TcpStream, bytes: &[u8], deadline: Instant) -> bool {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() || stream.set_write_timeout(Some(remaining)).is_err() {
        return false;
    }
    stream.write_all(bytes).is_ok()
}

/// Plain HTTP/1.0 probe — no HTTP client dependency for one health
/// check. Bounded by PROBE_DEADLINE end to end and stops at the end
/// of the header block, so a drip-feed cannot stall the supervisor.
fn probe(port: u16) -> Probe {
    let deadline = Instant::now() + PROBE_DEADLINE;
    let addr = format!("127.0.0.1:{port}");
    let Ok(sock) = addr.parse() else { return Probe::Down };
    let mut stream =
        match TcpStream::connect_timeout(&sock, Duration::from_millis(800).min(PROBE_DEADLINE)) {
            Ok(stream) => stream,
            // Refused = nothing listening = safe to spawn. Any other
            // connect failure (timeout, reset) means something is
            // there but not answering: foreign, do not spawn over it.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => return Probe::Down,
            Err(_) => return Probe::Foreign,
        };
    let req = format!(
        "GET /healthz HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\n\r\n"
    );
    if !write_within(&mut stream, req.as_bytes(), deadline) {
        return Probe::Foreign;
    }
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        // Fail closed if the timeout cannot be armed: reading
        // anyway would be the unbounded wait the deadline exists
        // to prevent.
        if stream.set_read_timeout(Some(remaining)).is_err() {
            break;
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() >= 8192
                    || raw.windows(4).any(|w| w == b"\r\n\r\n")
                    || raw.windows(2).any(|w| w == b"\n\n")
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    parse_probe_response(&raw)
}

/// A download destination that never silently overwrites: `name.ext`,
/// then `name (1).ext`, … Only the file-name component is kept.
fn unique_download_path(dir: &Path, file_name: &str) -> PathBuf {
    let base = Path::new(file_name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty() && n != "." && n != "..")
        .unwrap_or_else(|| "omniroute-download".into());
    let first = dir.join(&base);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (base.clone(), String::new()),
    };
    for n in 1..1000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    first
}

/// Splash hint for a supervisor status: the splash mirrors the tray
/// status text verbatim, this adds the plain-language next step.
fn splash_hint(status: &str) -> &'static str {
    if status.contains("port occupied") {
        "Another program holds this port. OmniRoute will not load or kill it — free the port and the gateway will start, or relaunch with OMNIROUTE_PORT set to a free port."
    } else if status.contains("keeps failing") {
        "Restart attempts have stopped. Check the gateway log named above, fix the cause, then use tray Restart server."
    } else if status.contains("not answering") || status.contains("wedged") {
        "The gateway process is alive but not answering. If it stays silent the shell will stop and restart it at the deadline."
    } else if status.contains("— stopped") {
        "The shell has stopped trying. Fix the cause named above, then use tray Restart server."
    } else if status.starts_with("stopped") {
        "The gateway is stopped. Use tray Restart server to start it."
    } else {
        ""
    }
}

/// States where a loaded dashboard is dead weight: show the splash
/// (with the true status) instead of a stale dashboard page.
fn needs_splash(status: &str) -> bool {
    status.starts_with("stopped")
        || status.contains("port occupied")
        || status.contains("keeps failing")
        || status.contains("— stopped")
        || status.contains("not answering")
        || status.contains("wedged")
}

/// Dashboard navigation is due only for a window someone can see:
/// a hidden-to-tray (or `--hidden` autostart) shell keeps the light
/// splash instead of loading the full dashboard into an unseen
/// webview, and the supervisor navigates within one loop of the
/// window being shown. A pending navigation retries only once stale.
fn dashboard_nav_due(
    navigated: bool,
    nav_pending: bool,
    pending_stale: bool,
    window_visible: bool,
) -> bool {
    window_visible && !navigated && (!nav_pending || pending_stale)
}

/// Whether this supervisor tick runs the /healthz probe. Deferral
/// is only for the steady tray-hidden state: window destroyed or
/// `--hidden`, a gateway we spawned (its crash is caught by the
/// per-tick child reap, not the probe), and the last probe healthy
/// less than the interval ago. A visible window, an adopted
/// external gateway (no child to reap — the probe is its only
/// death signal), a tray Restart or a child exit this tick, and
/// any non-healthy last probe all probe immediately, so crash
/// restart, reopen navigation and tray status keep the 500 ms
/// cadence where they are observable. The wedged-start clock is
/// anchored at the last healthy probe, so deferral cannot extend
/// the warn/kill deadlines.
fn health_probe_due(
    window_visible: bool,
    has_child: bool,
    force: bool,
    since_healthy: Option<Duration>,
) -> bool {
    if force || window_visible || !has_child {
        return true;
    }
    match since_healthy {
        Some(elapsed) => elapsed >= HIDDEN_HEALTHY_PROBE_INTERVAL,
        None => true,
    }
}

/// Whether this tick evals the status into the splash. A status
/// change evals once; a freshly loaded splash (recreated after
/// destroy-to-tray, or reloaded) evals even when the status is
/// unchanged, because the new page never saw the earlier eval the
/// supervisor's last-sent marker remembers. Steady state evals
/// never, hidden or visible.
fn splash_eval_due(
    navigated: bool,
    splash_loaded: bool,
    status_dirty: bool,
    last_sent: &str,
    status: &str,
) -> bool {
    !navigated && splash_loaded && (status_dirty || last_sent != status)
}

/// Whether this tick navigates the window back to the splash. Once
/// per status entry while the splash load is pending — the
/// last-nav marker suppresses repeats — but a dashboard load that
/// finished after that navigation was issued (`navigated` true
/// again, splash not loaded) is a dead dashboard back on screen,
/// so the marker must not suppress navigating away from it. The
/// marker only advances when the navigation actually issued, so a
/// failed navigate or a destroyed window retries next tick
/// instead of stranding the dead dashboard.
fn splash_nav_due(
    status: &str,
    splash_loaded: bool,
    navigated: bool,
    last_nav: &str,
) -> bool {
    needs_splash(status) && !splash_loaded && (navigated || last_nav != status)
}

/// A non-quit close destroys the window/webview to tray instead of
/// hiding it, so WebKit's processes and the loaded dashboard leave
/// RAM while tray-resident. A quit close proceeds as a real close.
fn close_destroys_to_tray(quitting: bool) -> bool {
    !quitting
}

/// Destroying the last window makes Tauri request exit; that exit
/// is prevented while the shell is tray-resident (gateway keeps
/// running). Only tray Quit, which sets `quitting` before asking
/// the app to exit, lets an exit request through.
fn prevent_exit_request(quitting: bool) -> bool {
    !quitting
}

/// Reopening after a destroy-to-tray: show the window if it still
/// exists, recreate it (fresh splash, supervisor reloads the
/// dashboard) if it was destroyed.
#[derive(Debug, PartialEq)]
enum ShowWindowAction {
    ShowExisting,
    Recreate,
}

fn show_window_action(window_exists: bool) -> ShowWindowAction {
    if window_exists {
        ShowWindowAction::ShowExisting
    } else {
        ShowWindowAction::Recreate
    }
}

/// The `window_visible` marker after a show attempt. It advances
/// to visible only when the show actually applied: a recreated
/// window is built visible, an existing one needs both `show` and
/// `unminimize` to land (either failing can leave it hidden or
/// minimized, and claiming visible would load the dashboard into
/// an unseen webview and stop the hidden-health-probe backoff
/// from applying). A failed redundant show of an already-visible
/// window does not hide it, so the previous marker stands. Focus
/// is not part of visibility: a focus failure leaves a shown
/// window shown.
fn window_visible_after_show(
    previous: bool,
    recreated: bool,
    show_ok: bool,
    unminimize_ok: bool,
) -> bool {
    previous || recreated || (show_ok && unminimize_ok)
}

/// The pending autostart-checkmark correction after the supervisor
/// tries to apply it. The correction clears only when the setter
/// landed and no newer toggle has replaced it meanwhile; a failed
/// setter (or a newer value) stays pending and retries next tick
/// instead of leaving a stale checkmark nothing re-syncs.
fn autostart_check_pending_after_apply(
    pending: Option<bool>,
    applied: bool,
    setter_ok: bool,
) -> Option<bool> {
    if setter_ok && pending == Some(applied) {
        None
    } else {
        pending
    }
}

/// Outcome of a supervisor autostart re-read, as
/// `(pending correction, resync still needed)`, or `None` to
/// leave both untouched. A failed read is unknown, never `false`:
/// treating it as off would fabricate a checkmark correction and
/// leave it stale forever, because nothing else re-reads the real
/// state. A generation change means a toggle landed during the
/// read, so its (newer) pending/resync state wins over this
/// possibly pre-toggle value.
fn autostart_resync_outcome(
    resync_needed: bool,
    gen_at_read: u64,
    current_gen: u64,
    actual: Option<bool>,
) -> Option<(Option<bool>, bool)> {
    if !resync_needed || gen_at_read != current_gen {
        return None;
    }
    Some(match actual {
        Some(actual) => (Some(actual), false),
        None => (None, true),
    })
}

/// Window geometry (logical pixels) carried across a
/// destroy-to-tray/recreate cycle, so reopening restores the size,
/// position and maximized state the user left instead of resetting
/// to the startup default every time. In-memory only: a fresh shell
/// start still uses the default, as before destroy-to-tray existed.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WindowGeometry {
    width: f64,
    height: f64,
    x: Option<f64>,
    y: Option<f64>,
    maximized: bool,
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 840.0,
            x: None,
            y: None,
            maximized: false,
        }
    }
}

impl WindowGeometry {
    /// Fold a fresh capture into the saved geometry. A maximized
    /// capture only flips the flag: its size/position are the whole
    /// screen, and saving those as the normal geometry would make
    /// un-maximizing after a recreate restore a screen-sized
    /// window. The last normal capture (or the default) is kept.
    /// Degenerate captures (a minimized window can report a
    /// near-zero size) never replace a sane geometry. A capture
    /// with no position (the position query errored) updates the
    /// size but keeps the saved position: advancing the saved
    /// geometry on that swallowed error would erase where the
    /// window was, and a close-time capture has no retry before
    /// the recreate restores it.
    fn merge_captured(&mut self, mut captured: WindowGeometry) {
        if captured.maximized {
            self.maximized = true;
            return;
        }
        if captured.width < 1.0 || captured.height < 1.0 {
            return;
        }
        if captured.x.is_none() {
            captured.x = self.x;
        }
        if captured.y.is_none() {
            captured.y = self.y;
        }
        *self = captured;
    }
}

/// Convert a physical-pixel capture to the logical geometry the
/// window builder takes. A bad scale factor or empty size yields
/// no capture rather than a geometry that would shrink the window.
fn window_geometry_from_physical(
    width: u32,
    height: u32,
    position: Option<(i32, i32)>,
    scale_factor: f64,
    maximized: bool,
) -> Option<WindowGeometry> {
    if width == 0 || height == 0 || !(scale_factor > 0.0) {
        return None;
    }
    Some(WindowGeometry {
        width: width as f64 / scale_factor,
        height: height as f64 / scale_factor,
        x: position.map(|(x, _)| x as f64 / scale_factor),
        y: position.map(|(_, y)| y as f64 / scale_factor),
        maximized,
    })
}

/// One monitor's usable area in logical pixels, the same space
/// `WindowGeometry` is restored in.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MonitorBounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

fn monitor_bounds_from_physical(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale_factor: f64,
) -> Option<MonitorBounds> {
    if width == 0 || height == 0 || !(scale_factor > 0.0) {
        return None;
    }
    Some(MonitorBounds {
        x: x as f64 / scale_factor,
        y: y as f64 / scale_factor,
        width: width as f64 / scale_factor,
        height: height as f64 / scale_factor,
    })
}

/// Keep a restored window reachable when the monitor it was left
/// on is gone (unplugged while tray-resident): a saved position
/// intersecting no current monitor would recreate fully
/// offscreen. Only that case moves — a window spanning monitors
/// or hanging partly off an edge is the user's layout and stays.
/// The window is clamped into the nearest remaining monitor,
/// shrinking to fit if that monitor is smaller. With no monitor
/// information the geometry stands: nothing proves it offscreen.
fn clamp_geometry_to_monitors(
    mut geometry: WindowGeometry,
    monitors: &[MonitorBounds],
) -> WindowGeometry {
    let (Some(x), Some(y)) = (geometry.x, geometry.y) else {
        return geometry;
    };
    let sane = |m: &MonitorBounds| {
        m.x.is_finite() && m.y.is_finite() && m.width > 0.0 && m.height > 0.0
    };
    let intersects = |m: &MonitorBounds| {
        x < m.x + m.width
            && x + geometry.width > m.x
            && y < m.y + m.height
            && y + geometry.height > m.y
    };
    if monitors.iter().filter(|m| sane(m)).any(|m| intersects(m)) {
        return geometry;
    }
    let gap = |m: &MonitorBounds| {
        let dx = (m.x - (x + geometry.width)).max(x - (m.x + m.width)).max(0.0);
        let dy = (m.y - (y + geometry.height)).max(y - (m.y + m.height)).max(0.0);
        dx * dx + dy * dy
    };
    let Some(nearest) = monitors
        .iter()
        .filter(|m| sane(m))
        .min_by(|a, b| gap(a).total_cmp(&gap(b)))
    else {
        return geometry;
    };
    geometry.width = geometry.width.min(nearest.width);
    geometry.height = geometry.height.min(nearest.height);
    geometry.x = Some(x.clamp(nearest.x, nearest.x + nearest.width - geometry.width));
    geometry.y = Some(y.clamp(nearest.y, nearest.y + nearest.height - geometry.height));
    geometry
}

/// Short tray title word for non-running states (Linux appindicator
/// shows the title beside the icon; the full status is in the menu
/// and tooltip). Running clears it — no panel clutter in the norm.
fn tray_title(status: &str) -> Option<&'static str> {
    if status.starts_with("running") {
        None
    } else if status.contains("port occupied") {
        Some("port taken")
    } else if status.contains("keeps failing") {
        Some("failed")
    } else if status.contains("not answering") || status.contains("wedged") {
        Some("not answering")
    } else if status.starts_with("stopped") {
        Some("stopped")
    } else if status.contains("invalid") {
        Some("check port")
    } else if status.contains("restarting") || status.contains("retrying") {
        Some("restarting")
    } else {
        Some("starting")
    }
}

/// JSON-escape a string for the splash eval call.
fn js_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for c in raw.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '<' => out.push_str("\\u003c"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct Inner {
    child: Option<Child>,
    owned: bool,
    /// instance_id of the gateway we spawned or adopted; a change means
    /// it restarted or was replaced, so re-adopt deliberately.
    instance_id: Option<String>,
    /// True only once the dashboard page actually finished loading —
    /// a navigate() call that errored or hung must be retried.
    navigated: bool,
    nav_pending_since: Option<Instant>,
    /// Splash page finished loading, so a status eval will land.
    splash_loaded: bool,
    /// The loaded splash has not been sent the current status yet:
    /// set on every splash page load, cleared by the supervisor
    /// after a successful eval.
    splash_status_dirty: bool,
    /// Bumped on every splash load, so the supervisor clearing
    /// `splash_status_dirty` after an eval cannot erase the dirty
    /// mark of a splash that reloaded during that eval.
    splash_load_gen: u64,
    /// Window shown (not destroyed to tray / `--hidden` autostart).
    /// Tracked at the transitions the shell itself makes —
    /// destroy-to-tray and show/recreate — so the supervisor never
    /// loads the dashboard into a webview nobody can see.
    window_visible: bool,
    /// Autostart checkmark correction waiting to be applied: set
    /// by the tray toggle to the re-read real state, applied by
    /// the supervisor (the sole applier, so a newer toggle simply
    /// overwrites it) and cleared only when `set_checked` lands.
    autostart_check_pending: Option<bool>,
    /// The real autostart state is unknown (a read errored at
    /// startup or around a toggle), so the checkmark cannot be
    /// trusted yet: the supervisor re-reads until it succeeds,
    /// then records the result as the pending correction above.
    autostart_resync_needed: bool,
    /// Bumped whenever the toggle/startup path records new
    /// autostart state, so a supervisor re-read that started
    /// before a toggle cannot overwrite the toggle's newer state
    /// with a pre-toggle value.
    autostart_gen: u64,
    /// Last known window geometry, restored when the window is
    /// recreated after a destroy-to-tray. Survives
    /// `note_window_destroyed` on purpose.
    window_geometry: WindowGeometry,
    restart_requested: bool,
    /// Latched by a clean exit 0; cleared by tray Restart or by a
    /// gateway answering on the port again.
    stopped_cleanly: bool,
    /// True while the answering gateway is one we adopted, not spawned.
    /// If it disappears (operator Shutdown), latch stopped instead of
    /// resurrecting a replacement over the intentional stop.
    adopted_external: bool,
    /// One budget for crashes, spawn failures and wedged starts.
    failures: Vec<Instant>,
    capped: bool,
    /// When the spawned child was last seen NOT answering: set at
    /// spawn, reset on every healthy probe. The wedged-start
    /// deadline measures from here, so one slow probe after a long
    /// healthy run cannot kill a working gateway.
    child_since: Option<Instant>,
    startup_warned: bool,
    /// Tray notice (e.g. external-restart explanation) that the
    /// per-loop status refresh must not overwrite immediately.
    notice_until: Option<Instant>,
    status: String,
}

impl Inner {
    /// Record a failure and decide backoff vs cap.
    fn record_failure(&mut self) -> ExitAction {
        let now = Instant::now();
        self.failures.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
        self.failures.push(now);
        let action = exit_action(false, self.failures.len());
        if action == ExitAction::CrashCap {
            self.capped = true;
        }
        action
    }

    /// A healthy probe restarts the wedged-start clock: the deadline
    /// is "not answering for STARTUP_DEADLINE", not "alive that
    /// long". Only for a child we spawned — an adopted gateway has
    /// no wedged-start deadline to reset.
    fn note_healthy(&mut self) {
        if self.child.is_some() {
            self.child_since = Some(Instant::now());
            self.startup_warned = false;
        }
    }

    /// The window/webview is gone (destroy-to-tray): every flag the
    /// supervisor keys navigation on resets, so a recreated window
    /// starts from the splash and reloads the dashboard instead of
    /// trusting state from the destroyed page.
    fn note_window_destroyed(&mut self) {
        self.window_visible = false;
        self.navigated = false;
        self.nav_pending_since = None;
        self.splash_loaded = false;
        self.splash_status_dirty = false;
    }

    /// A splash page finished loading: it shows its default text
    /// until the supervisor evals the status into it, even if that
    /// status is unchanged since the previous splash.
    fn note_splash_loaded(&mut self) {
        self.splash_loaded = true;
        self.splash_status_dirty = true;
        self.splash_load_gen = self.splash_load_gen.wrapping_add(1);
        self.navigated = false;
        self.nav_pending_since = None;
    }
}

/// Poll `try_wait` until the child exits or `timeout` passes.
/// Returns true only when the exit was observed. The stop path
/// uses this for every wait so quit/restart can never block
/// forever on a child (or signal helper) that will not die.
fn wait_within(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
    }
}

struct Supervisor {
    inner: Mutex<Inner>,
    quitting: AtomicBool,
    port: u16,
}

impl Supervisor {
    fn new(port: u16, status: String) -> Self {
        Self {
            inner: Mutex::new(Inner {
                child: None,
                owned: false,
                instance_id: None,
                navigated: false,
                nav_pending_since: None,
                splash_loaded: false,
                splash_status_dirty: false,
                splash_load_gen: 0,
                window_visible: true,
                autostart_check_pending: None,
                autostart_resync_needed: false,
                autostart_gen: 0,
                window_geometry: WindowGeometry::default(),
                restart_requested: false,
                stopped_cleanly: false,
                adopted_external: false,
                failures: Vec::new(),
                capped: false,
                child_since: None,
                startup_warned: false,
                notice_until: None,
                status,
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
        if inner.adopted_external && inner.child.is_none() && !inner.stopped_cleanly {
            // We did not start this gateway; "Restart" cannot restart
            // it and must not spawn a second one over it. Say so.
            inner.status =
                "external gateway — restart it where it runs; the shell did not start it".into();
            inner.notice_until = Some(Instant::now() + Duration::from_secs(10));
            return;
        }
        inner.restart_requested = true;
        inner.stopped_cleanly = false;
        inner.failures.clear();
        inner.capped = false;
    }

    /// Stop the gateway only if we spawned it. SIGTERM, grace, SIGKILL.
    /// The child is taken out under the lock, but the wait happens
    /// without it — holding the mutex for the whole drain blocked the
    /// tray, status and quit paths for up to the full grace.
    fn stop_owned(&self) {
        self.stop_owned_within(None);
    }

    /// `grace_cap` bounds the SIGTERM wait (wedged child); None waits
    /// the full configured drain grace (normal quit/restart).
    fn stop_owned_within(&self, grace_cap: Option<Duration>) {
        let (child, owned) = {
            let mut inner = self.inner.lock().unwrap();
            let owned = inner.owned;
            inner.owned = false;
            inner.instance_id = None;
            inner.navigated = false;
            inner.nav_pending_since = None;
            inner.child_since = None;
            inner.startup_warned = false;
            (inner.child.take(), owned)
        };
        if let Some(mut child) = child {
            if owned {
                // SIGTERM via kill(1) is Unix-only; on other platforms
                // there is no graceful signal to send a child we own,
                // so fall through to the wait + hard kill below instead
                // of shelling a command that cannot exist there.
                #[cfg(unix)]
                match Command::new("kill")
                    .arg("-TERM")
                    .arg(child.id().to_string())
                    .spawn()
                {
                    Ok(mut killer) => {
                        // Bounded like every stop-path wait: a
                        // hanging kill(1) must not freeze quit
                        // before the grace/SIGKILL path even runs.
                        if !wait_within(&mut killer, STOP_WAIT_TIMEOUT) {
                            let _ = killer.kill();
                            if !wait_within(&mut killer, STOP_WAIT_TIMEOUT) {
                                // Still unreaped: hand it to the
                                // detached reaper instead of
                                // dropping it into a zombie.
                                let _ = reap_in_background(killer);
                            }
                            eprintln!(
                                "[omniroute-gui] kill -TERM {} did not finish; continuing stop",
                                child.id()
                            );
                        }
                    }
                    Err(_) => {
                        eprintln!("[omniroute-gui] kill -TERM {} failed", child.id());
                    }
                }
                // No signal was sent off Unix, so waiting out the
                // drain grace there only hangs quit before the hard
                // kill; go straight to it.
                #[cfg(unix)]
                let grace = stop_grace(
                    std::env::var("OMNIROUTE_SHUTDOWN_GRACE_SECONDS")
                        .ok()
                        .as_deref(),
                );
                #[cfg(not(unix))]
                let grace = Duration::ZERO;
                let grace = grace_cap.map_or(grace, |cap| grace.min(cap));
                if !wait_within(&mut child, grace) {
                    let _ = child.kill();
                }
            }
            // Bounded reap: after SIGKILL this is normally instant,
            // but a child in uninterruptible sleep can outlast any
            // wait, and quit must not hang on it (see
            // STOP_WAIT_TIMEOUT).
            if !wait_within(&mut child, STOP_WAIT_TIMEOUT) {
                eprintln!(
                    "[omniroute-gui] gateway {} did not exit within {}s; not blocking quit on it",
                    child.id(),
                    STOP_WAIT_TIMEOUT.as_secs()
                );
                // Quit stays unblocked, but the child is reaped
                // whenever it does die instead of zombifying.
                let _ = reap_in_background(child);
            }
        }
    }

    fn spawn_gateway(&self) -> Result<(), String> {
        if self.quitting.load(Ordering::SeqCst) {
            return Err("quitting".into());
        }
        let bin = gateway_binary()?;
        let dir = data_dir();
        let _ = std::fs::create_dir_all(&dir);
        // Pin the canonical absolute path as both cwd and
        // OMNIROUTE_DATA_DIR: a relative (or symlinked) value would
        // resolve differently inside the child than here.
        let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
        let mut cmd = Command::new(&bin);
        // Force loopback: a stray HOST=0.0.0.0 in the desktop session
        // or .env must not LAN-expose the GUI-spawned gateway. An
        // adopted external gateway keeps its operator-chosen bind.
        // cwd is the data dir, never the shell's cwd: the gateway
        // reads cwd/.env as its last config layer, and launching the
        // GUI from an untrusted directory must not feed it config.
        cmd.args(["serve", "--host", "127.0.0.1", "--port", &self.port.to_string(), "--no-open"])
            .env("PORT", self.port.to_string())
            .env("HOST", "127.0.0.1")
            .env("OMNIROUTE_DATA_DIR", &dir)
            .env_remove("DATA_DIR")
            .env(
                "OMNIROUTE_SHUTDOWN_GRACE_SECONDS",
                std::env::var("OMNIROUTE_SHUTDOWN_GRACE_SECONDS")
                    .ok()
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(|s| s.min(60).to_string())
                    .unwrap_or_else(|| "10".into()),
            );
        if dir.is_dir() {
            cmd.current_dir(&dir);
        }
        // If the shell dies without running its quit path (SIGKILL,
        // crash), the gateway gets SIGTERM instead of orphaning.
        #[cfg(target_os = "linux")]
        set_pdeathsig(&mut cmd);
        // Gateway output goes to a log file the tray status can point
        // at; inheriting stdio discarded crash output when the GUI
        // was launched from a desktop session.
        match open_gateway_log() {
            Some(log) => {
                if let Ok(mut header) = log.try_clone() {
                    let _ = writeln!(
                        header,
                        "[omniroute-gui] spawning {} serve --port {}",
                        bin.display(),
                        self.port
                    );
                }
                match log.try_clone() {
                    Ok(stderr) => {
                        cmd.stdout(Stdio::from(log)).stderr(Stdio::from(stderr));
                    }
                    Err(_) => {
                        cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
                    }
                }
            }
            None => {
                cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
            }
        }
        match cmd.spawn() {
            Ok(child) => {
                {
                    let mut inner = self.inner.lock().unwrap();
                    inner.child = Some(child);
                    inner.owned = true;
                    inner.stopped_cleanly = false;
                    inner.child_since = Some(Instant::now());
                    inner.startup_warned = false;
                    inner.status = "starting".into();
                }
                // Quit raced the spawn: do not leave an orphan behind.
                if self.quitting.load(Ordering::SeqCst) {
                    self.stop_owned();
                    return Err("quitting".into());
                }
                Ok(())
            }
            Err(e) => Err(format!("cannot spawn {}: {e}", bin.display())),
        }
    }
}

/// PR_SET_PDEATHSIG=SIGTERM for the gateway child (Linux).
///
/// Order is the fix: arm first, then re-check the parent. Checking
/// first leaves a window where the shell dies between getppid and
/// prctl, the child is reparented, and pdeathsig then arms against
/// the new parent -- no SIGTERM ever arrives and the gateway
/// orphans holding the port. Armed first, every interleaving is
/// covered: shell already gone (ppid changed, bail instead of
/// exec), or shell dies after arming (SIGTERM is delivered).
/// Delivery alone is not enough: an ignored SIGTERM disposition
/// and a blocked-signal mask both survive exec, so a shell
/// launched with SIGTERM ignored would have its death signal
/// discarded by the gateway before its handler registers. The
/// child therefore resets SIGTERM to the default disposition and
/// unblocks it before arming; resetting after arming would leave
/// a window where the delivered signal is still ignored. SIGINT
/// gets the same reset: the gateway registers a graceful SIGINT
/// handler at serve() entry, but a shell launched backgrounded
/// inherits SIGINT ignored (POSIX async launch) and a blocked
/// mask would pend Ctrl-C past that registration, defeating the
/// graceful path and the second-signal force-exit. SIGHUP gets
/// the opposite disposition for the same reason: the gateway's
/// intent is to log and ignore it, but only an inherited ignore
/// survives exec -- a shell launched from a terminal inherits
/// the default, so a hangup before the gateway's handler
/// registers would kill it. The child therefore sets SIGHUP to
/// SIG_IGN (never SIG_DFL) and unblocks it; the gateway's
/// handler registration at serve() entry overrides the ignore,
/// so later hangups are still logged.
#[cfg(target_os = "linux")]
fn set_pdeathsig(cmd: &mut Command) {
    set_pdeathsig_for(cmd, std::process::id() as i32);
}

#[cfg(target_os = "linux")]
fn set_pdeathsig_for(cmd: &mut Command, shell_pid: i32) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(move || arm_pdeathsig(shell_pid));
    }
}

/// (signum, disposition) pairs the prepare step forces before
/// exec, and unblocks: SIGTERM/SIGINT to SIG_DFL (0) so the
/// death signal and Ctrl-C take effect before the gateway's
/// handlers register, SIGHUP to SIG_IGN (1) so a hangup in that
/// same window cannot kill a gateway whose intent is to ignore
/// it. Every signal the gateway handles must appear here with
/// the disposition its intent requires pre-registration.
#[cfg(target_os = "linux")]
const PRE_EXEC_SIGNAL_DISPOSITIONS: [(i32, usize); 3] = [(15, 0), (2, 0), (1, 1)];

/// Runs in the forked child before exec: async-signal-safe syscalls
/// only, no allocation or locks.
#[cfg(target_os = "linux")]
fn arm_pdeathsig(shell_pid: i32) -> std::io::Result<()> {
    extern "C" {
        fn prctl(option: i32, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> i32;
        fn getppid() -> i32;
        fn signal(signum: i32, handler: usize) -> usize;
        fn sigemptyset(set: *mut [usize; 16]) -> i32;
        fn sigaddset(set: *mut [usize; 16], signum: i32) -> i32;
        fn sigprocmask(how: i32, set: *const [usize; 16], oldset: *mut [usize; 16]) -> i32;
    }
    arm_pdeathsig_with(
        shell_pid,
        || {
            // SIG_ERR = (void *)-1. An inherited disposition
            // survives exec: SIG_IGN would discard the death
            // signal (and a pre-registration Ctrl-C), SIG_DFL
            // would let a hangup kill before the gateway's
            // ignore handler registers, and a blocked mask would
            // pend any of them past that registration. Force the
            // intended disposition for each signal first.
            for (signum, disposition) in PRE_EXEC_SIGNAL_DISPOSITIONS {
                if unsafe { signal(signum, disposition) } == usize::MAX {
                    return Err(std::io::Error::last_os_error());
                }
            }
            // glibc/musl sigset_t is 128 bytes.
            let mut set = [0usize; 16];
            unsafe {
                sigemptyset(&mut set);
                for (signum, _) in PRE_EXEC_SIGNAL_DISPOSITIONS {
                    sigaddset(&mut set, signum);
                }
                // SIG_UNBLOCK = 1.
                if sigprocmask(1, &set, std::ptr::null_mut()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        },
        || {
            // PR_SET_PDEATHSIG = 1, SIGTERM = 15.
            if unsafe { prctl(1, 15, 0, 0, 0) } != 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        },
        || unsafe { getppid() },
    )
}

/// Prepare-then-arm-then-recheck, with the syscalls injected so
/// tests can pin the order. Callers in the forked child must pass
/// only async-signal-safe operations. A prepare or arm failure
/// propagates (spawn fails closed) and later steps are not run.
#[cfg(target_os = "linux")]
fn arm_pdeathsig_with(
    shell_pid: i32,
    prepare: impl FnOnce() -> std::io::Result<()>,
    arm: impl FnOnce() -> std::io::Result<()>,
    ppid: impl FnOnce() -> i32,
) -> std::io::Result<()> {
    prepare()?;
    arm()?;
    if ppid() != shell_pid {
        return Err(std::io::Error::from_raw_os_error(1));
    }
    Ok(())
}

/// Supervisor loop: keep a healthy gateway on the port, navigate the
/// window to the dashboard once it answers, restart on crash (capped).
fn supervise(
    app: tauri::AppHandle,
    sup: Arc<Supervisor>,
    status_item: MenuItem<tauri::Wry>,
    restart_item: MenuItem<tauri::Wry>,
    autostart_item: CheckMenuItem<tauri::Wry>,
    tray: Option<TrayIcon<tauri::Wry>>,
) {
    let mut last_status = String::new();
    let mut last_splash_status = String::new();
    let mut last_splash_nav = String::new();
    let mut last_restart_label = String::new();
    let mut last_restart_enabled: Option<bool> = None;
    let mut last_healthy_probe: Option<Instant> = None;
    while !sup.quitting.load(Ordering::SeqCst) {
        // Tray Restart and a child exit force a probe this tick:
        // the spawn decision below must not wait out the
        // hidden-healthy probe backoff.
        let mut force_probe = false;
        // Manual restart from the tray.
        if sup.inner.lock().unwrap().restart_requested {
            sup.inner.lock().unwrap().restart_requested = false;
            force_probe = true;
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
            force_probe = true;
            let action = {
                let mut inner = sup.inner.lock().unwrap();
                inner.child = None;
                inner.owned = false;
                inner.instance_id = None;
                inner.navigated = false;
                inner.nav_pending_since = None;
                inner.child_since = None;
                inner.startup_warned = false;
                if clean {
                    inner.stopped_cleanly = true;
                    inner.status = "stopped — Restart server to start".into();
                    ExitAction::CleanStop
                } else {
                    inner.record_failure()
                }
            };
            match action {
                ExitAction::CleanStop => {}
                ExitAction::CrashCap => {
                    sup.set_status(&format!(
                        "gateway keeps failing — stopped (see {})",
                        gateway_log_path().display()
                    ));
                }
                ExitAction::RestartAfter(backoff) => {
                    sup.set_status("gateway crashed — restarting");
                    std::thread::sleep(Duration::from_secs(backoff));
                }
            }
        }

        let (has_child, window_visible) = {
            let inner = sup.inner.lock().unwrap();
            (inner.child.is_some(), inner.window_visible)
        };
        // None = probe deferred (hidden + healthy spawned gateway);
        // every dispatch branch below is guarded on a probe having
        // run, so a deferred tick only syncs tray/splash status.
        let probe = if health_probe_due(
            window_visible,
            has_child,
            force_probe,
            last_healthy_probe.map(|t| t.elapsed()),
        ) {
            Some(probe(sup.port))
        } else {
            None
        };
        match &probe {
            Some(Probe::Ours { .. }) => last_healthy_probe = Some(Instant::now()),
            Some(_) => last_healthy_probe = None,
            None => {}
        }
        let probe_ran = probe.is_some();
        if matches!(probe, Some(Probe::Foreign)) && !has_child {
            // Something else owns the port: warn, do not load the
            // dashboard from it, do not kill it, do not spawn over it
            // (spawning would crash-loop on bind failure and misreport
            // the owner as a crashing gateway). With a child of our
            // own alive, a Foreign/Down probe is the wedged-child path
            // below instead: our child gets its kill deadline first,
            // and only then does the foreign owner get reported.
            let mut inner = sup.inner.lock().unwrap();
            inner.status = "port occupied by a program that is not answering as OmniRoute".into();
            inner.navigated = false;
            inner.nav_pending_since = None;
        } else if let Some(Probe::Ours {
            instance_id,
            version,
        }) = probe
        {
            let navigate = {
                let mut inner = sup.inner.lock().unwrap();
                inner.note_healthy();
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
                    inner.nav_pending_since = None;
                    if !has_child {
                        inner.owned = false;
                    }
                }
                if instance_id.is_some() {
                    inner.instance_id = instance_id;
                }
                if !inner
                    .notice_until
                    .is_some_and(|t| t > Instant::now())
                {
                    inner.status = match &version {
                    Some(v) if v != EXPECTED_VERSION => {
                        format!("running (gateway v{v}, shell expects v{EXPECTED_VERSION})")
                    }
                        _ if inner.owned => "running".into(),
                        _ => "running (external)".into(),
                    };
                }
                // Navigate until the page load actually finishes; a
                // pending navigation older than the timeout retries.
                // Hidden to tray, navigation waits for the window to
                // be shown instead of loading the dashboard unseen.
                let pending_stale = inner
                    .nav_pending_since
                    .is_some_and(|t| t.elapsed() > NAV_PENDING_TIMEOUT);
                if dashboard_nav_due(
                    inner.navigated,
                    inner.nav_pending_since.is_some(),
                    pending_stale,
                    inner.window_visible,
                ) {
                    inner.nav_pending_since = Some(Instant::now());
                    true
                } else {
                    false
                }
            };
            if navigate {
                match app.get_webview_window("main") {
                    Some(win) => {
                        let url = format!("http://127.0.0.1:{}/dashboard", sup.port);
                        let parsed = url.parse();
                        match parsed {
                            Ok(url) => {
                                if let Err(e) = win.navigate(url) {
                                    eprintln!("[omniroute-gui] navigate failed: {e}");
                                    sup.inner.lock().unwrap().nav_pending_since = None;
                                }
                            }
                            Err(_) => {
                                sup.inner.lock().unwrap().nav_pending_since = None;
                            }
                        }
                    }
                    None => {
                        sup.inner.lock().unwrap().nav_pending_since = None;
                    }
                }
            }
        } else if probe_ran && has_child {
            // Spawned but not answering yet: warn, then treat a
            // wedged-but-alive gateway as a failure at the deadline
            // instead of leaving the splash up forever.
            let wedged = {
                let mut inner = sup.inner.lock().unwrap();
                match inner.child_since {
                    Some(since) if since.elapsed() > STARTUP_DEADLINE => true,
                    Some(since) if since.elapsed() > STARTUP_WARN && !inner.startup_warned => {
                        inner.startup_warned = true;
                        inner.status = format!(
                            "gateway not answering — will stop and restart it if still silent at {}s (see {})",
                            STARTUP_DEADLINE.as_secs(),
                            gateway_log_path().display()
                        );
                        false
                    }
                    _ => false,
                }
            };
            if wedged && !sup.quitting.load(Ordering::SeqCst) {
                eprintln!(
                    "[omniroute-gui] gateway did not answer within {}s; stopping it",
                    STARTUP_DEADLINE.as_secs()
                );
                sup.set_status("gateway wedged — stopping it");
                sup.stop_owned_within(Some(WEDGED_KILL_GRACE));
                let action = sup.inner.lock().unwrap().record_failure();
                match action {
                    ExitAction::CrashCap => sup.set_status(&format!(
                        "gateway keeps failing to start — stopped (see {})",
                        gateway_log_path().display()
                    )),
                    ExitAction::RestartAfter(backoff) => {
                        sup.set_status("gateway failed to start — restarting");
                        std::thread::sleep(Duration::from_secs(backoff));
                    }
                    ExitAction::CleanStop => {}
                }
            }
        } else if probe_ran {
            {
                let mut inner = sup.inner.lock().unwrap();
                if inner.adopted_external && inner.instance_id.is_some() {
                    // Adopted gateway stopped answering: intentional
                    // stop until tray Restart, not a spawn trigger.
                    inner.adopted_external = false;
                    inner.instance_id = None;
                    inner.navigated = false;
                    inner.nav_pending_since = None;
                    inner.stopped_cleanly = true;
                    inner.status = "stopped — Restart server to start".into();
                }
            }
            // Nothing healthy and nothing spawned: start our own, unless
            // the failure cap or a latched clean stop says stay down.
            let spawn = {
                let mut inner = sup.inner.lock().unwrap();
                let now = Instant::now();
                inner.failures.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
                if inner.failures.len() <= MAX_RESTARTS {
                    inner.capped = false;
                }
                should_spawn(has_child, inner.capped, inner.stopped_cleanly)
            };
            if spawn && !sup.quitting.load(Ordering::SeqCst) {
                if let Err(e) = sup.spawn_gateway() {
                    if !sup.quitting.load(Ordering::SeqCst) {
                        eprintln!("[omniroute-gui] {e}");
                        let action = sup.inner.lock().unwrap().record_failure();
                        match action {
                            ExitAction::CrashCap => {
                                sup.set_status(&format!("{e} — stopped, Restart server to retry"))
                            }
                            ExitAction::RestartAfter(backoff) => {
                                sup.set_status(&format!("{e} — retrying"));
                                std::thread::sleep(Duration::from_secs(backoff));
                            }
                            ExitAction::CleanStop => {}
                        }
                    }
                }
            }
        }

        let status = sup.status();
        if status != last_status {
            let line = format!("Server: 127.0.0.1:{} · {status}", sup.port);
            // The last-applied marker advances only when every
            // setter landed; advancing on a swallowed error would
            // leave the tray stale until the next status change,
            // because nothing else re-triggers the sync. The tray
            // and menu items outlive window destroy/recreate, so a
            // retry next tick is the whole recovery.
            let mut applied = status_item.set_text(&line).is_ok();
            if let Some(tray) = &tray {
                // Tooltip carries the full truth where the platform
                // supports it (Linux appindicator ignores tooltips);
                // the short title word shows beside the icon there.
                applied &= tray.set_tooltip(Some(format!("OmniRoute — {line}"))).is_ok();
                applied &= tray.set_title(tray_title(&status)).is_ok();
            }
            if applied {
                last_status = status.clone();
            }
        }
        if !needs_splash(&status) {
            // Leaving a splash state re-arms the splash navigation
            // for the next entry, independent of tray sync above.
            last_splash_nav.clear();
        }
        let (restart_label, restart_enabled) = {
            let inner = sup.inner.lock().unwrap();
            if inner.adopted_external && inner.child.is_none() && !inner.stopped_cleanly {
                // Adopted gateway: Restart cannot restart a process
                // the shell did not start, so disable it (label says
                // why) instead of a click that only explains itself.
                (
                    "Restart server (external — not started by shell)".to_string(),
                    false,
                )
            } else {
                ("Restart server".to_string(), true)
            }
        };
        // Same marker rule as the tray status: a swallowed setter
        // error must not mark the label/enabled state applied, or
        // it stays wrong across destroy/recreate until it changes
        // again.
        if restart_label != last_restart_label
            && restart_item.set_text(&restart_label).is_ok()
        {
            last_restart_label = restart_label;
        }
        if last_restart_enabled != Some(restart_enabled)
            && restart_item.set_enabled(restart_enabled).is_ok()
        {
            last_restart_enabled = Some(restart_enabled);
        }
        // Same marker rule for the autostart checkmark: the tray
        // toggle records the re-read real state as pending and
        // this loop applies it, clearing the pending correction
        // only when the setter landed. A swallowed set_checked
        // error in the click handler would leave a stale
        // checkmark that nothing else ever re-syncs.
        // Unknown autostart state (a read errored) re-reads here
        // until it succeeds; only a real value becomes the
        // pending correction below. No per-tick log: the path
        // that marked the resync already logged the error.
        let (autostart_resync_needed, autostart_gen) = {
            let inner = sup.inner.lock().unwrap();
            (inner.autostart_resync_needed, inner.autostart_gen)
        };
        if autostart_resync_needed {
            let actual = app.autolaunch().is_enabled().ok();
            let mut inner = sup.inner.lock().unwrap();
            if let Some((pending, resync_needed)) = autostart_resync_outcome(
                inner.autostart_resync_needed,
                autostart_gen,
                inner.autostart_gen,
                actual,
            ) {
                inner.autostart_check_pending = pending;
                inner.autostart_resync_needed = resync_needed;
            }
        }
        let autostart_pending = sup.inner.lock().unwrap().autostart_check_pending;
        if let Some(actual) = autostart_pending {
            let setter_ok = autostart_item.set_checked(actual).is_ok();
            let mut inner = sup.inner.lock().unwrap();
            inner.autostart_check_pending = autostart_check_pending_after_apply(
                inner.autostart_check_pending,
                actual,
                setter_ok,
            );
        }
        // Splash mirrors tray truth: a dead dashboard (stopped latch,
        // crash cap, foreign owner, wedged) goes back to the splash,
        // and the splash text is the same status line as the tray.
        let (navigated, splash_loaded, splash_status_dirty, splash_load_gen) = {
            let inner = sup.inner.lock().unwrap();
            (
                inner.navigated,
                inner.splash_loaded,
                inner.splash_status_dirty,
                inner.splash_load_gen,
            )
        };
        // Keyed on splash_loaded, not navigated: several paths clear
        // navigated before this sync, and the dashboard page is
        // still what is on screen. Navigate once per status entry;
        // the marker and flags only move when the navigation
        // actually issued, so a failed navigate or a destroyed
        // window (recreate loads the splash itself) cannot strand
        // a dead dashboard behind an advanced marker.
        if splash_nav_due(&status, splash_loaded, navigated, &last_splash_nav) {
            let issued = match app.get_webview_window("main") {
                Some(win) => match "tauri://localhost/index.html".parse() {
                    Ok(url) => match win.navigate(url) {
                        Ok(()) => true,
                        Err(e) => {
                            eprintln!("[omniroute-gui] navigate to splash failed: {e}");
                            false
                        }
                    },
                    Err(e) => {
                        eprintln!("[omniroute-gui] splash url invalid: {e}");
                        false
                    }
                },
                None => false,
            };
            if issued {
                let mut inner = sup.inner.lock().unwrap();
                inner.navigated = false;
                inner.nav_pending_since = None;
                inner.splash_loaded = false;
                inner.splash_status_dirty = false;
                last_splash_nav = status.clone();
                last_splash_status.clear();
            }
        } else if splash_eval_due(
            navigated,
            splash_loaded,
            splash_status_dirty,
            &last_splash_status,
            &status,
        ) {
            if let Some(win) = app.get_webview_window("main") {
                let js = format!(
                    "window.__omnirouteStatus && window.__omnirouteStatus({}, {});",
                    js_string(&format!("Server: 127.0.0.1:{} · {status}", sup.port)),
                    js_string(splash_hint(&status)),
                );
                if win.eval(js).is_ok() {
                    last_splash_status = status.clone();
                    let mut inner = sup.inner.lock().unwrap();
                    if inner.splash_load_gen == splash_load_gen {
                        inner.splash_status_dirty = false;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Whether a geometry capture may proceed, and its maximized
/// flag. Minimized/fullscreen windows report geometry that is
/// not the user's normal window, so they capture nothing. An
/// unknown state (a state query errored) also captures nothing:
/// treating that error as `false` would save a minimized,
/// fullscreen or maximized screen-sized geometry as the normal
/// one, and a close-time capture has no retry before the
/// recreate restores it. Resize/move events re-trigger capture,
/// so skipping one tick loses nothing.
fn geometry_capture_maximized(
    minimized: Option<bool>,
    fullscreen: Option<bool>,
    maximized: Option<bool>,
) -> Option<bool> {
    match (minimized, fullscreen, maximized) {
        (Some(false), Some(false), Some(maximized)) => Some(maximized),
        _ => None,
    }
}

/// Capture the live window's geometry for the next recreate.
/// Minimized/fullscreen windows report geometry that is not the
/// user's normal window, so they capture nothing and the last
/// normal capture stands.
fn capture_window_geometry(win: &tauri::WebviewWindow) -> Option<WindowGeometry> {
    let maximized = geometry_capture_maximized(
        win.is_minimized().ok(),
        win.is_fullscreen().ok(),
        win.is_maximized().ok(),
    )?;
    let size = win.inner_size().ok()?;
    let position = win.outer_position().ok().map(|p| (p.x, p.y));
    window_geometry_from_physical(
        size.width,
        size.height,
        position,
        win.scale_factor().ok()?,
        maximized,
    )
}

/// Build the main window with every handler wired. Used at startup
/// and again on tray Open after a destroy-to-tray, so a recreated
/// window is identical to the first one — same pinned webview data
/// dir (session cookie survives), same navigation/download/
/// permission policy, same destroy-on-close, and the geometry the
/// destroyed window was left at.
fn create_main_window(
    app: &tauri::AppHandle,
    sup: &Arc<Supervisor>,
    visible: bool,
) -> tauri::Result<tauri::WebviewWindow> {
    let port = sup.port;
    let sup_nav = sup.clone();
    let sup_new_window = sup.clone();
    let app_new_window = app.clone();
    // Pin the webview data directory explicitly (the app local data
    // dir, Tauri's Linux default) so cookies and localStorage — the
    // dashboard's 7-day session cookie — persist across GUI restarts
    // and destroy/recreate cycles by construction, not by
    // framework-default luck. Note the other half: sessions are
    // server-side state, so restarting a shell-owned gateway still
    // invalidates them until the gateway persists sessions; an
    // adopted/external gateway keeps the session across a GUI
    // restart.
    let webview_data_dir = match app.path().app_local_data_dir() {
        Ok(dir) => {
            if let Err(e) = std::fs::create_dir_all(&dir) {
                eprintln!(
                    "[omniroute-gui] cannot create webview data dir {}: {e}",
                    dir.display()
                );
            }
            Some(dir)
        }
        Err(e) => {
            eprintln!("[omniroute-gui] cannot resolve app local data dir: {e}");
            None
        }
    };
    let geometry = sup.inner.lock().unwrap().window_geometry;
    // The monitor the window was left on may have been unplugged
    // while tray-resident; never restore fully offscreen.
    let monitors: Vec<MonitorBounds> = app
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .filter_map(|monitor| {
            let area = monitor.work_area();
            monitor_bounds_from_physical(
                area.position.x,
                area.position.y,
                area.size.width,
                area.size.height,
                monitor.scale_factor(),
            )
        })
        .collect();
    let geometry = clamp_geometry_to_monitors(geometry, &monitors);
    let mut win_builder =
        WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
            .title("OmniRoute")
            .inner_size(geometry.width, geometry.height)
            .min_inner_size(900.0, 600.0)
            .maximized(geometry.maximized)
            .background_color(tauri::window::Color(20, 18, 16, 255))
            .visible(visible);
    if let (Some(x), Some(y)) = (geometry.x, geometry.y) {
        win_builder = win_builder.position(x, y);
    }
    if let Some(dir) = webview_data_dir {
        win_builder = win_builder.data_directory(dir);
    }
    let win = win_builder
        .on_navigation(move |url| {
            // Dashboard + splash stay in-window; everything else
            // goes to the system browser.
            match classify_url(url.scheme(), url.host_str(), url.port(), port) {
                NavAction::InWindow => true,
                NavAction::External => {
                    open_external(url.as_str());
                    false
                }
                NavAction::Deny => false,
            }
        })
        .on_new_window(move |url, _features| {
            // target=_blank / window.open: without this handler
            // those links are dead. External URLs go to the system
            // browser, gateway URLs load in the main window,
            // anything else is denied. Never open a second webview
            // with native access.
            match classify_url(url.scheme(), url.host_str(), url.port(), sup_new_window.port) {
                NavAction::InWindow => {
                    if let Some(win) = app_new_window.get_webview_window("main") {
                        let _ = win.navigate(url);
                    }
                }
                NavAction::External => open_external(url.as_str()),
                NavAction::Deny => {}
            }
            NewWindowResponse::Deny
        })
        .on_download(move |_webview, event| match event {
            DownloadEvent::Requested { url, destination } => {
                // Only dashboard exports: blob/data URLs the page
                // generated, or the gateway origin. A download from
                // anywhere else is denied.
                let allowed = matches!(url.scheme(), "blob" | "data")
                    || classify_url(url.scheme(), url.host_str(), url.port(), port)
                        == NavAction::InWindow;
                if !allowed {
                    eprintln!(
                        "[omniroute-gui] denied download from {}",
                        url_for_log(url.as_str())
                    );
                    return false;
                }
                let downloads = std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join("Downloads"))
                    .unwrap_or_else(|| PathBuf::from("Downloads"));
                let _ = std::fs::create_dir_all(&downloads);
                let name = destination
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "omniroute-download".into());
                *destination = unique_download_path(&downloads, &name);
                eprintln!("[omniroute-gui] downloading to {}", destination.display());
                true
            }
            DownloadEvent::Finished { url, path, success } => {
                if success {
                    eprintln!(
                        "[omniroute-gui] download finished: {}",
                        path.as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| url_for_log(url.as_str()))
                    );
                } else {
                    eprintln!(
                        "[omniroute-gui] download failed: {}",
                        url_for_log(url.as_str())
                    );
                }
                true
            }
            _ => true,
        })
        .on_permission_request(|_webview, _kind| {
            // The dashboard needs no camera/mic/location/
            // notifications; deny instead of prompting.
            eprintln!("[omniroute-gui] denied webview permission request");
            PermissionResponse::Deny
        })
        .on_page_load(move |_window, payload| {
            if payload.event() != PageLoadEvent::Finished {
                return;
            }
            if payload.url().scheme() == "http"
                && classify_url(
                    payload.url().scheme(),
                    payload.url().host_str(),
                    payload.url().port(),
                    sup_nav.port,
                ) == NavAction::InWindow
            {
                let mut inner = sup_nav.inner.lock().unwrap();
                inner.navigated = true;
                inner.splash_loaded = false;
                inner.splash_status_dirty = false;
                inner.nav_pending_since = None;
            } else if matches!(payload.url().scheme(), "tauri" | "about") {
                // Splash is up: supervisor status evals land now,
                // and this fresh page needs one even if the status
                // is unchanged since the previous splash.
                sup_nav.inner.lock().unwrap().note_splash_loaded();
            }
        })
        .build()?;

    // Non-quit close destroys to tray; Quit (tray) really quits.
    // The handler looks the window up by label instead of capturing
    // its handle, so no handle/listener cycle keeps the destroyed
    // window's Rust side alive.
    let sup_close = sup.clone();
    let app_close = app.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            if close_destroys_to_tray(sup_close.quitting.load(Ordering::SeqCst)) {
                api.prevent_close();
                match app_close.get_webview_window("main") {
                    Some(win) => {
                        // Capture geometry before the window is
                        // gone; the recreate restores it.
                        let captured = capture_window_geometry(&win);
                        {
                            let mut inner = sup_close.inner.lock().unwrap();
                            if let Some(geometry) = captured {
                                inner.window_geometry.merge_captured(geometry);
                            }
                            inner.note_window_destroyed();
                        }
                        if let Err(e) = win.destroy() {
                            // Destroy failed: the window is still on
                            // screen, so say so — the supervisor then
                            // reloads the dashboard into it instead of
                            // treating a visible window as tray-resident.
                            eprintln!("[omniroute-gui] destroy to tray failed: {e}");
                            sup_close.inner.lock().unwrap().window_visible = true;
                        }
                    }
                    None => sup_close.inner.lock().unwrap().note_window_destroyed(),
                }
            }
        }
        // Track normal geometry as it changes, so maximizing then
        // closing still remembers the pre-maximize size/position
        // (a maximized capture alone would only keep the flag).
        WindowEvent::Resized(_) | WindowEvent::Moved(_) => {
            if let Some(geometry) = app_close
                .get_webview_window("main")
                .and_then(|win| capture_window_geometry(&win))
            {
                sup_close
                    .inner
                    .lock()
                    .unwrap()
                    .window_geometry
                    .merge_captured(geometry);
            }
        }
        _ => {}
    });
    Ok(win)
}

fn show_window(app: &tauri::AppHandle, sup: &Arc<Supervisor>) {
    // The visible marker advances only when the show applied
    // (see window_visible_after_show): marking it before the
    // setters would claim a window nobody can see is visible on
    // a swallowed show/unminimize error, so the supervisor would
    // load the dashboard into the unseen webview. The supervisor
    // reads the marker on its next loop either way.
    let previous = sup.inner.lock().unwrap().window_visible;
    let (win, recreated) = match show_window_action(app.get_webview_window("main").is_some()) {
        ShowWindowAction::ShowExisting => (app.get_webview_window("main"), false),
        ShowWindowAction::Recreate => match create_main_window(app, sup, true) {
            Ok(win) => (Some(win), true),
            Err(e) => {
                eprintln!("[omniroute-gui] cannot recreate main window: {e}");
                sup.inner.lock().unwrap().window_visible = false;
                return;
            }
        },
    };
    let Some(win) = win else {
        // Vanished between the existence check and the lookup:
        // there is no window to call visible.
        sup.inner.lock().unwrap().window_visible = false;
        return;
    };
    let show_ok = match win.show() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("[omniroute-gui] cannot show main window: {e}");
            false
        }
    };
    let unminimize_ok = match win.unminimize() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("[omniroute-gui] cannot unminimize main window: {e}");
            false
        }
    };
    if let Err(e) = win.set_focus() {
        eprintln!("[omniroute-gui] cannot focus main window: {e}");
    }
    sup.inner.lock().unwrap().window_visible =
        window_visible_after_show(previous, recreated, show_ok, unminimize_ok);
}

fn main() {
    // Identity flags answer without launching the GUI, so a bug report
    // can name the shell build (parity with the gateway's --version).
    // args_os + lossy: a non-UTF8 argument is an unknown argument
    // (exit 2), not a panic from env::args.
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let hidden = match parse_args(&args) {
        Ok(CliAction::Version) => {
            println!("omniroute-gui {VERSION_LONG}");
            return;
        }
        Ok(CliAction::Help) => {
            println!("omniroute-gui {VERSION_LONG} — OmniRoute desktop shell");
            println!("{USAGE}");
            return;
        }
        Ok(CliAction::Run { hidden }) => hidden,
        Err(unknown) => {
            eprintln!("omniroute-gui: unknown argument {unknown:?}");
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    let (port, port_warning) = port();
    if let Some(w) = &port_warning {
        eprintln!("[omniroute-gui] {w}");
    }
    let sup = Arc::new(Supervisor::new(
        port,
        port_warning.unwrap_or_else(|| "starting".into()),
    ));
    sup.inner.lock().unwrap().window_visible = !hidden;
    let sup_setup = sup.clone();
    let sup_quit = sup.clone();
    let sup_single = sup.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(
            move |app, _args, _cwd| {
                show_window(app, &sup_single);
            },
        ))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ))
        .setup(move |app| {
            let port = sup_setup.port;
            create_main_window(app.handle(), &sup_setup, !hidden)?;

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
            let autostart_on = match app.autolaunch().is_enabled() {
                Ok(on) => on,
                Err(e) => {
                    // Unknown is not off: the item must be built
                    // with some value, but mark the state for a
                    // supervisor re-read instead of leaving a
                    // possibly wrong checkmark nothing re-syncs.
                    eprintln!("[omniroute-gui] cannot read autostart state: {e}");
                    let mut inner = sup_setup.inner.lock().unwrap();
                    inner.autostart_resync_needed = true;
                    inner.autostart_gen += 1;
                    false
                }
            };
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
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("OmniRoute")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(move |app, event| match event.id().as_ref() {
                    "open" => show_window(app, &sup_tray),
                    "restart" => sup_tray.request_restart(),
                    "autostart" => {
                        let launcher = app.autolaunch();
                        // Unknown is not off: toggling blind on a
                        // failed read could enable an already-on
                        // autostart (a no-op the user reads as a
                        // failed disable), and correcting the
                        // checkmark to a fabricated value would
                        // leave it stale. Mark a resync instead;
                        // the supervisor re-reads and corrects the
                        // checkmark to the real state.
                        let actual = match launcher.is_enabled() {
                            Ok(now_on) => {
                                let result = if now_on {
                                    launcher.disable()
                                } else {
                                    launcher.enable()
                                };
                                if let Err(e) = result {
                                    eprintln!("[omniroute-gui] autostart toggle failed: {e}");
                                }
                                // The checkmark shows the real state,
                                // re-read after the toggle — never the
                                // hoped-for one.
                                match launcher.is_enabled() {
                                    Ok(actual) => Some(actual),
                                    Err(e) => {
                                        eprintln!(
                                            "[omniroute-gui] cannot re-read autostart state: {e}"
                                        );
                                        None
                                    }
                                }
                            }
                            Err(e) => {
                                eprintln!("[omniroute-gui] cannot read autostart state: {e}");
                                None
                            }
                        };
                        // Record a known value as a pending
                        // correction for the supervisor to apply
                        // (and retry until the setter lands); an
                        // unknown one marks a resync. Either way
                        // bump the generation so an in-flight
                        // supervisor re-read cannot overwrite this
                        // newer state.
                        let mut inner = sup_tray.inner.lock().unwrap();
                        inner.autostart_check_pending = actual;
                        inner.autostart_resync_needed = actual.is_none();
                        inner.autostart_gen += 1;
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
            // A tray failure (no StatusNotifier host, missing
            // appindicator) must not abort the app: the window and
            // supervisor still work, close-to-tray just has no tray
            // to reopen from — say so in the log.
            let tray_icon = match tray.build(app) {
                Ok(icon) => Some(icon),
                Err(e) => {
                    eprintln!("[omniroute-gui] tray unavailable, continuing without it: {e}");
                    None
                }
            };

            let app_handle = app.handle().clone();
            std::thread::spawn(move || {
                supervise(
                    app_handle,
                    sup_setup,
                    status_item,
                    restart_item,
                    autostart_item,
                    tray_icon,
                )
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error building OmniRoute GUI")
        .run(move |_app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                if prevent_exit_request(sup_quit.quitting.load(Ordering::SeqCst)) {
                    // Last window destroyed to tray: the shell and
                    // its gateway stay up tray-resident. Only tray
                    // Quit (which sets `quitting` before app.exit)
                    // lets an exit request through.
                    api.prevent_exit();
                } else {
                    sup_quit.stop_owned();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r30f_version_long_carries_build_id() {
        assert!(VERSION_LONG.starts_with(concat!(env!("CARGO_PKG_VERSION"), "+")));
        assert!(VERSION_LONG.len() > env!("CARGO_PKG_VERSION").len() + 1);
    }

    #[test]
    fn url_log_form_is_scheme_and_host_only() {
        // Path, query, fragment, userinfo and port can all carry
        // tokens or payload; none of them reach the log.
        assert_eq!(
            url_for_log("https://user:secret@example.com:8443/path?token=abc#frag"),
            "https://example.com"
        );
        assert_eq!(url_for_log("http://127.0.0.1:20129/dashboard"), "http://127.0.0.1");
        assert_eq!(url_for_log("http://[::1]:20129/dashboard"), "http://[::1]");
        // Opaque schemes (data:/blob: downloads carry the payload
        // itself) log as the scheme alone.
        assert_eq!(url_for_log("data:text/plain;base64,SGVsbG8="), "data:");
        assert_eq!(url_for_log("blob:https://example.com/550e8400"), "blob:");
        assert_eq!(url_for_log("mailto:someone@example.com"), "mailto:");
        assert_eq!(url_for_log("not a url"), "unknown:");
        assert_eq!(url_for_log(""), "unknown:");
    }

    #[test]
    fn unknown_flags_are_usage_errors_not_launches() {
        let args = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_args(&args(&[])), Ok(CliAction::Run { hidden: false }));
        assert_eq!(
            parse_args(&args(&["--hidden"])),
            Ok(CliAction::Run { hidden: true })
        );
        assert_eq!(parse_args(&args(&["--version"])), Ok(CliAction::Version));
        assert_eq!(parse_args(&args(&["-h"])), Ok(CliAction::Help));
        // Unknown flag, positional, and unknown-alongside-version all
        // error (main exits 2) instead of launching the GUI.
        assert!(parse_args(&args(&["--bogus"])).is_err());
        assert!(parse_args(&args(&["serve"])).is_err());
        assert!(parse_args(&args(&["--version", "--bogus"])).is_err());
        assert!(parse_args(&args(&["--hidden=true"])).is_err());
    }

    #[test]
    fn splash_and_tray_mirror_supervisor_truth() {
        let foreign = "port occupied by a program that is not answering as OmniRoute";
        assert!(needs_splash(foreign));
        assert!(needs_splash("stopped — Restart server to start"));
        assert!(needs_splash("gateway keeps failing — stopped (see /tmp/x)"));
        assert!(needs_splash("gateway not answering — will stop and restart it"));
        assert!(!needs_splash("running"));
        assert!(!needs_splash("starting"));
        assert!(splash_hint(foreign).contains("Another program holds this port"));
        assert!(splash_hint("stopped — Restart server to start").contains("tray Restart"));
        assert_eq!(splash_hint("running"), "");
        assert_eq!(tray_title("running (external)"), None);
        assert_eq!(tray_title(foreign), Some("port taken"));
        assert_eq!(tray_title("stopped — Restart server to start"), Some("stopped"));
        assert_eq!(js_string("a\"b<c\\d"), "\"a\\\"b\\u003cc\\\\d\"");
    }

    #[test]
    fn dashboard_navigation_waits_for_a_visible_window() {
        // Hidden to tray / `--hidden` autostart: never load the full
        // dashboard into an unseen webview, even with nothing pending.
        assert!(!dashboard_nav_due(false, false, false, false));
        assert!(!dashboard_nav_due(false, true, true, false));
        // Shown: navigate once, then only retry a stale pending load.
        assert!(dashboard_nav_due(false, false, false, true));
        assert!(!dashboard_nav_due(false, true, false, true));
        assert!(dashboard_nav_due(false, true, true, true));
        // Already loaded: no renavigation while it stays up.
        assert!(!dashboard_nav_due(true, false, false, true));
    }

    #[test]
    fn health_probe_backs_off_only_hidden_healthy_spawned() {
        let recent = Some(Duration::from_millis(500));
        // Steady tray-hidden + healthy spawned gateway: defer
        // until the interval, then probe again.
        assert!(!health_probe_due(false, true, false, recent));
        assert!(!health_probe_due(
            false,
            true,
            false,
            Some(HIDDEN_HEALTHY_PROBE_INTERVAL - Duration::from_millis(1))
        ));
        assert!(health_probe_due(
            false,
            true,
            false,
            Some(HIDDEN_HEALTHY_PROBE_INTERVAL)
        ));
        // No healthy probe yet (startup, or last probe down/foreign
        // cleared it): never defer.
        assert!(health_probe_due(false, true, false, None));
        // Visible window: reopen navigation and splash truth keep
        // the 500 ms cadence.
        assert!(health_probe_due(true, true, false, recent));
        // Adopted external gateway has no child to reap, so the
        // probe is its only death signal: never defer.
        assert!(health_probe_due(false, false, false, recent));
        // Tray Restart / child exit this tick forces the spawn
        // decision now, not after the backoff.
        assert!(health_probe_due(false, true, true, recent));
    }

    #[test]
    fn fresh_splash_gets_status_eval_even_when_status_unchanged() {
        let status = "stopped — Restart server to start";
        // Steady splash, status already sent: no eval churn, hidden
        // or visible.
        assert!(!splash_eval_due(false, true, false, status, status));
        // Status changed under a loaded splash: eval once.
        assert!(splash_eval_due(false, true, false, "starting", status));
        // Recreated/reloaded splash, status unchanged since the
        // destroyed page was sent it: the fresh page still needs
        // the eval, or it keeps its default text.
        assert!(splash_eval_due(false, true, true, status, status));
        // No eval into a dashboard or a splash that has not loaded.
        assert!(!splash_eval_due(true, true, true, "", status));
        assert!(!splash_eval_due(false, false, true, "", status));
        // Every splash load marks the status dirty; destroying the
        // window clears it with the other navigation flags.
        let sup = Supervisor::new(DEFAULT_PORT, status.into());
        let mut inner = sup.inner.lock().unwrap();
        inner.navigated = true;
        inner.nav_pending_since = Some(Instant::now());
        let gen_before = inner.splash_load_gen;
        inner.note_splash_loaded();
        assert_ne!(inner.splash_load_gen, gen_before);
        assert!(inner.splash_loaded);
        assert!(inner.splash_status_dirty);
        assert!(!inner.navigated);
        assert!(inner.nav_pending_since.is_none());
        inner.note_window_destroyed();
        assert!(!inner.splash_status_dirty);
    }

    #[test]
    fn splash_nav_retries_until_it_lands() {
        let status = "stopped — Restart server to start";
        // Dead dashboard on screen, splash not loaded: navigate.
        assert!(splash_nav_due(status, false, false, ""));
        // Navigation issued for this status and the splash load is
        // pending: no repeat navigation every tick.
        assert!(!splash_nav_due(status, false, false, status));
        // Splash already up: the status eval path owns it.
        assert!(!splash_nav_due(status, true, false, ""));
        // A dashboard load that finished after the splash
        // navigation was issued puts the dead dashboard back on
        // screen; the marker must not suppress navigating away.
        assert!(splash_nav_due(status, false, true, status));
        // Running/starting never navigates to the splash, even
        // with a dashboard up and no marker.
        assert!(!splash_nav_due("running", false, true, ""));
        assert!(!splash_nav_due("starting", false, false, ""));
        // A failed navigate or destroyed window leaves the marker
        // unadvanced in the supervisor, so the next tick is still
        // due instead of stranding the dead dashboard.
        let last_nav_after_failure = "";
        assert!(splash_nav_due(status, false, false, last_nav_after_failure));
    }

    #[test]
    fn close_destroys_to_tray_and_reopen_recreates() {
        // Non-quit close destroys the webview; a quit close is a
        // real close.
        assert!(close_destroys_to_tray(false));
        assert!(!close_destroys_to_tray(true));
        // Destroying the last window must not exit the shell or its
        // gateway; tray Quit (quitting set first) may exit.
        assert!(prevent_exit_request(false));
        assert!(!prevent_exit_request(true));
        // Reopen shows a surviving window and recreates a destroyed
        // one.
        assert_eq!(show_window_action(true), ShowWindowAction::ShowExisting);
        assert_eq!(show_window_action(false), ShowWindowAction::Recreate);
        // Destroy resets every navigation/visibility flag the
        // supervisor keys on, so the recreated window reloads the
        // dashboard instead of trusting the destroyed page's state.
        let sup = Supervisor::new(DEFAULT_PORT, "running".into());
        let mut inner = sup.inner.lock().unwrap();
        inner.window_visible = true;
        inner.navigated = true;
        inner.nav_pending_since = Some(Instant::now());
        inner.splash_loaded = true;
        inner.note_window_destroyed();
        assert!(!inner.window_visible);
        assert!(!inner.navigated);
        assert!(inner.nav_pending_since.is_none());
        assert!(!inner.splash_loaded);
        // While destroyed, no dashboard load is due; once recreated
        // and shown, it is due again.
        assert!(!dashboard_nav_due(
            inner.navigated,
            false,
            false,
            inner.window_visible
        ));
        inner.window_visible = true;
        assert!(dashboard_nav_due(
            inner.navigated,
            false,
            false,
            inner.window_visible
        ));
    }

    #[test]
    fn window_visible_advances_only_on_an_applied_show() {
        // Hidden existing window, show and unminimize both land:
        // visible, and the deferred dashboard load is due.
        assert!(window_visible_after_show(false, false, true, true));
        // Either setter failing can leave it hidden or minimized:
        // the marker must not claim visible on a swallowed error,
        // or the dashboard loads into an unseen webview.
        assert!(!window_visible_after_show(false, false, false, true));
        assert!(!window_visible_after_show(false, false, true, false));
        assert!(!window_visible_after_show(false, false, false, false));
        // A recreated window is built visible, so it counts even
        // if the redundant show/unminimize then error.
        assert!(window_visible_after_show(false, true, false, false));
        // A failed redundant show does not hide a window that was
        // already visible.
        assert!(window_visible_after_show(true, false, false, false));
    }

    #[test]
    fn autostart_checkmark_correction_retries_until_it_lands() {
        // Setter lands and nothing newer replaced the correction:
        // pending clears.
        assert_eq!(
            autostart_check_pending_after_apply(Some(true), true, true),
            None
        );
        assert_eq!(
            autostart_check_pending_after_apply(Some(false), false, true),
            None
        );
        // Setter fails: the correction stays pending for the next
        // supervisor tick instead of leaving a stale checkmark.
        assert_eq!(
            autostart_check_pending_after_apply(Some(true), true, false),
            Some(true)
        );
        // A newer toggle replaced the correction while the old one
        // was being applied: the newer value stays pending even
        // though the old setter landed.
        assert_eq!(
            autostart_check_pending_after_apply(Some(false), true, true),
            Some(false)
        );
        // No correction pending stays none.
        assert_eq!(autostart_check_pending_after_apply(None, true, true), None);
    }

    #[test]
    fn autostart_unknown_state_resyncs_instead_of_claiming_off() {
        // Re-read succeeds: the real value becomes the pending
        // correction and the resync clears.
        assert_eq!(
            autostart_resync_outcome(true, 3, 3, Some(true)),
            Some((Some(true), false))
        );
        assert_eq!(
            autostart_resync_outcome(true, 3, 3, Some(false)),
            Some((Some(false), false))
        );
        // Re-read fails again: unknown stays unknown — no
        // fabricated off correction, resync retries next tick.
        assert_eq!(
            autostart_resync_outcome(true, 3, 3, None),
            Some((None, true))
        );
        // A toggle landed during the read (generation moved): its
        // newer state wins, this possibly pre-toggle value is
        // dropped untouched.
        assert_eq!(autostart_resync_outcome(true, 3, 4, Some(false)), None);
        assert_eq!(autostart_resync_outcome(true, 3, 4, None), None);
        // No resync needed: nothing to do.
        assert_eq!(autostart_resync_outcome(false, 3, 3, Some(true)), None);
    }

    #[test]
    fn window_geometry_survives_destroy_and_recreate() {
        // Physical capture converts by scale factor, position
        // included; a bad scale or empty size captures nothing.
        let normal =
            window_geometry_from_physical(2000, 1200, Some((200, 100)), 2.0, false).unwrap();
        assert_eq!(
            normal,
            WindowGeometry {
                width: 1000.0,
                height: 600.0,
                x: Some(100.0),
                y: Some(50.0),
                maximized: false,
            }
        );
        assert_eq!(
            window_geometry_from_physical(2000, 1200, None, 0.0, false),
            None
        );
        assert_eq!(window_geometry_from_physical(0, 1200, None, 1.0, false), None);

        let sup = Supervisor::new(DEFAULT_PORT, "running".into());
        let mut inner = sup.inner.lock().unwrap();
        assert_eq!(inner.window_geometry, WindowGeometry::default());
        // Resize/move captures replace the saved geometry, and a
        // destroy does not reset it: the recreate restores what
        // the user left, not the 1280x840 startup default.
        inner.window_geometry.merge_captured(normal);
        inner.note_window_destroyed();
        assert_eq!(inner.window_geometry, normal);
        // Maximizing then closing keeps the normal geometry and
        // only flips the flag, so un-maximizing after a recreate
        // returns to the normal size instead of a screen-sized one.
        let maximized =
            window_geometry_from_physical(3840, 2160, Some((0, 0)), 2.0, true).unwrap();
        inner.window_geometry.merge_captured(maximized);
        assert_eq!(
            inner.window_geometry,
            WindowGeometry {
                maximized: true,
                ..normal
            }
        );
        // A degenerate (minimized-style) capture replaces nothing.
        let degenerate = WindowGeometry {
            width: 0.0,
            height: 0.0,
            x: Some(0.0),
            y: Some(0.0),
            maximized: false,
        };
        inner.window_geometry.merge_captured(degenerate);
        assert_eq!(
            inner.window_geometry,
            WindowGeometry {
                maximized: true,
                ..normal
            }
        );
        // Un-maximizing captures the normal geometry again, flag
        // cleared.
        inner.window_geometry.merge_captured(normal);
        assert_eq!(inner.window_geometry, normal);
    }

    #[test]
    fn geometry_capture_never_advances_on_a_query_error() {
        // Known normal/maximized states capture with their flag.
        assert_eq!(
            geometry_capture_maximized(Some(false), Some(false), Some(false)),
            Some(false)
        );
        assert_eq!(
            geometry_capture_maximized(Some(false), Some(false), Some(true)),
            Some(true)
        );
        // Minimized/fullscreen capture nothing, as before.
        assert_eq!(
            geometry_capture_maximized(Some(true), Some(false), Some(false)),
            None
        );
        assert_eq!(
            geometry_capture_maximized(Some(false), Some(true), Some(false)),
            None
        );
        // A swallowed state-query error must not read as `false`:
        // that would save screen-sized geometry as the normal
        // geometry (or clear the maximized flag) with no retry
        // after a close-time capture.
        assert_eq!(geometry_capture_maximized(None, Some(false), Some(false)), None);
        assert_eq!(geometry_capture_maximized(Some(false), None, Some(false)), None);
        assert_eq!(geometry_capture_maximized(Some(false), Some(false), None), None);

        // A position-less capture (position query errored) updates
        // the size but keeps the saved position instead of
        // erasing it.
        let mut saved = WindowGeometry {
            width: 1000.0,
            height: 600.0,
            x: Some(100.0),
            y: Some(50.0),
            maximized: false,
        };
        saved.merge_captured(WindowGeometry {
            width: 1100.0,
            height: 650.0,
            x: None,
            y: None,
            maximized: false,
        });
        assert_eq!(
            saved,
            WindowGeometry {
                width: 1100.0,
                height: 650.0,
                x: Some(100.0),
                y: Some(50.0),
                maximized: false,
            }
        );
        // A capture that does carry a position still replaces it.
        saved.merge_captured(WindowGeometry {
            width: 1100.0,
            height: 650.0,
            x: Some(200.0),
            y: Some(80.0),
            maximized: false,
        });
        assert_eq!((saved.x, saved.y), (Some(200.0), Some(80.0)));
    }

    #[test]
    fn restored_geometry_clamps_off_a_removed_monitor() {
        // Physical work area converts by the monitor's scale.
        assert_eq!(
            monitor_bounds_from_physical(3840, 0, 3840, 2160, 2.0),
            Some(MonitorBounds {
                x: 1920.0,
                y: 0.0,
                width: 1920.0,
                height: 1080.0,
            })
        );
        assert_eq!(monitor_bounds_from_physical(0, 0, 1920, 1080, 0.0), None);

        let remaining = [MonitorBounds {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1040.0,
        }];
        // Left on a second monitor that is now gone: clamped fully
        // into the remaining one, size and maximized flag kept.
        let orphaned = WindowGeometry {
            width: 1280.0,
            height: 840.0,
            x: Some(2200.0),
            y: Some(100.0),
            maximized: true,
        };
        assert_eq!(
            clamp_geometry_to_monitors(orphaned, &remaining),
            WindowGeometry {
                x: Some(640.0),
                y: Some(100.0),
                ..orphaned
            }
        );
        // Bigger than the remaining monitor: shrinks to fit it.
        let oversized = WindowGeometry {
            width: 2560.0,
            height: 1440.0,
            x: Some(-3000.0),
            y: Some(-200.0),
            maximized: false,
        };
        assert_eq!(
            clamp_geometry_to_monitors(oversized, &remaining),
            WindowGeometry {
                width: 1920.0,
                height: 1040.0,
                x: Some(0.0),
                y: Some(0.0),
                maximized: false,
            }
        );
        // Spanning two monitors or hanging partly off an edge is
        // the user's layout: untouched.
        let two = [
            remaining[0],
            MonitorBounds {
                x: 1920.0,
                ..remaining[0]
            },
        ];
        let spanning = WindowGeometry {
            x: Some(1500.0),
            ..orphaned
        };
        assert_eq!(clamp_geometry_to_monitors(spanning, &two), spanning);
        let partial = WindowGeometry {
            x: Some(-400.0),
            ..orphaned
        };
        assert_eq!(clamp_geometry_to_monitors(partial, &remaining), partial);
        // No monitor information, or no saved position: stands.
        assert_eq!(clamp_geometry_to_monitors(orphaned, &[]), orphaned);
        assert_eq!(
            clamp_geometry_to_monitors(WindowGeometry::default(), &remaining),
            WindowGeometry::default()
        );
    }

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

    #[test]
    fn invalid_port_is_reported_not_silent() {
        assert_eq!(resolve_port(Some("20130".into()), None), (20130, None));
        assert_eq!(resolve_port(None, Some("20131".into())), (20131, None));
        assert_eq!(resolve_port(None, None), (DEFAULT_PORT, None));
        let (p, warn) = resolve_port(Some("banana".into()), Some("20131".into()));
        assert_eq!(p, DEFAULT_PORT);
        assert!(warn.unwrap().contains("OMNIROUTE_PORT"));
        assert_eq!(parse_port("0"), None);
        assert_eq!(parse_port("65536"), None);
        assert_eq!(parse_port(" 20129 "), Some(20129));
    }

    #[test]
    fn stop_grace_matches_gateway_clamp_plus_margin() {
        assert_eq!(stop_grace(None), Duration::from_secs(12));
        assert_eq!(stop_grace(Some("0")), Duration::from_secs(2));
        assert_eq!(stop_grace(Some("60")), Duration::from_secs(62));
        assert_eq!(stop_grace(Some("999")), Duration::from_secs(62));
        assert_eq!(stop_grace(Some("junk")), Duration::from_secs(12));
    }

    #[test]
    fn url_classification_allowlists_gateway_origin() {
        assert_eq!(
            classify_url("http", Some("127.0.0.1"), Some(20129), 20129),
            NavAction::InWindow
        );
        assert_eq!(
            classify_url("http", Some("localhost"), Some(20129), 20129),
            NavAction::InWindow
        );
        // Same host, other port: external, not the dashboard.
        assert_eq!(
            classify_url("http", Some("127.0.0.1"), Some(9999), 20129),
            NavAction::External
        );
        assert_eq!(
            classify_url("https", Some("github.com"), None, 20129),
            NavAction::External
        );
        assert_eq!(classify_url("mailto", None, None, 20129), NavAction::External);
        assert_eq!(classify_url("file", None, None, 20129), NavAction::Deny);
        assert_eq!(classify_url("javascript", None, None, 20129), NavAction::Deny);
        assert_eq!(classify_url("tauri", Some("localhost"), None, 20129), NavAction::InWindow);
    }

    #[test]
    fn probe_requires_exact_identity_in_header_block() {
        let ours = b"HTTP/1.1 200 OK\r\nx-omniroute-service: omniroute-rust\r\nx-omniroute-version: 1.2.3\r\nx-omniroute-instance-id: abc-123\r\n\r\n{}";
        assert_eq!(
            parse_probe_response(ours),
            Probe::Ours {
                instance_id: Some("abc-123".into()),
                version: Some("1.2.3".into()),
            }
        );
        // Identity only in the body proves nothing.
        let body_only = b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\r\nx-omniroute-service: omniroute-rust\r\n";
        assert_eq!(parse_probe_response(body_only), Probe::Foreign);
        // Conflicting duplicate identity headers are foreign.
        let dup = b"HTTP/1.1 200 OK\r\nx-omniroute-service: omniroute-rust\r\nx-omniroute-service: other\r\n\r\n";
        assert_eq!(parse_probe_response(dup), Probe::Foreign);
        // Anything that answered (or accepted then stayed silent)
        // without identifying is Foreign, never Down: Down is only
        // connection-refused, the one case where spawning is safe.
        // A foreign 503/404 or a silent listener used to read as
        // Down, so the shell spawned over it and crash-looped on
        // bind failure, misreporting the owner as a crashing gateway.
        assert_eq!(parse_probe_response(b"HTTP/1.1 503 Nope\r\n\r\n"), Probe::Foreign);
        assert_eq!(parse_probe_response(b"HTTP/1.1 404 Nope\r\n\r\n"), Probe::Foreign);
        assert_eq!(parse_probe_response(b""), Probe::Foreign);
        assert_eq!(parse_probe_response(b"200 OK\r\n\r\n"), Probe::Foreign);
        assert_eq!(parse_probe_response(b"hello\r\n\r\n"), Probe::Foreign);
        // Junk identity values are dropped, service still identifies.
        let junk = b"HTTP/1.1 200 OK\r\nx-omniroute-service: omniroute-rust\r\nx-omniroute-version: <script>\r\n\r\n";
        assert_eq!(
            parse_probe_response(junk),
            Probe::Ours {
                instance_id: None,
                version: None,
            }
        );
    }

    #[test]
    fn probe_write_is_bounded_by_remaining_deadline() {
        use std::io::Read as _;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        // Expired budget: nothing is written and no timeout is
        // armed — the old bare write_all had no bound at all, so a
        // peer that accepts but never reads could park the
        // supervisor loop past PROBE_DEADLINE.
        assert!(!write_within(
            &mut stream,
            b"ping",
            Instant::now() - Duration::from_millis(1)
        ));
        assert_eq!(stream.write_timeout().unwrap(), None);
        // Live budget: the write timeout is armed at (at most) the
        // remaining budget and the bytes arrive.
        assert!(write_within(
            &mut stream,
            b"ping",
            Instant::now() + Duration::from_millis(500)
        ));
        let armed = stream
            .write_timeout()
            .unwrap()
            .expect("write timeout must be armed");
        assert!(!armed.is_zero() && armed <= Duration::from_millis(500));
        let mut buf = [0u8; 4];
        peer.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
    }

    #[cfg(unix)]
    #[test]
    fn gateway_discovery_requires_executable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("omniroute-gui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("omniroute");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        // Not executable yet: override and PATH both reject it.
        assert!(gateway_binary_from(
            Some(bin.to_string_lossy().into_owned()),
            None,
            Path::new("/nonexistent/omniroute"),
            Some(dir.to_string_lossy().into_owned()),
        )
        .is_err());
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            gateway_binary_from(
                Some(bin.to_string_lossy().into_owned()),
                None,
                Path::new("/nonexistent/omniroute"),
                None,
            )
            .unwrap(),
            bin
        );
        // Bare name resolves via PATH; empty PATH entry (cwd) is skipped.
        assert_eq!(
            gateway_binary_from(
                None,
                None,
                Path::new("/nonexistent/omniroute"),
                Some(format!(":{}", dir.display())),
            )
            .unwrap(),
            bin
        );
        // A directory named omniroute is not a gateway.
        let dir2 = dir.join("sub");
        std::fs::create_dir_all(dir2.join("omniroute")).unwrap();
        assert!(gateway_binary_from(
            None,
            Some(dir2),
            Path::new("/nonexistent/omniroute"),
            Some(String::new()),
        )
        .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_budget_caps_after_max_restarts() {
        let sup = Supervisor::new(DEFAULT_PORT, "starting".into());
        let mut inner = sup.inner.lock().unwrap();
        for _ in 0..MAX_RESTARTS {
            assert!(matches!(inner.record_failure(), ExitAction::RestartAfter(_)));
            assert!(!inner.capped);
        }
        assert_eq!(inner.record_failure(), ExitAction::CrashCap);
        assert!(inner.capped);
    }

    #[test]
    fn relative_data_dir_absolutizes_against_shell_cwd() {
        let cwd = Path::new("/home/op");
        assert_eq!(
            absolutize(Path::new("gw-data"), Some(cwd)),
            PathBuf::from("/home/op/gw-data")
        );
        assert_eq!(
            absolutize(Path::new("/srv/gw"), Some(cwd)),
            PathBuf::from("/srv/gw")
        );
        assert_eq!(absolutize(Path::new("gw-data"), None), PathBuf::from("gw-data"));
    }

    #[cfg(unix)]
    #[test]
    fn healthy_probe_resets_wedged_start_clock() {
        let sup = Supervisor::new(DEFAULT_PORT, "starting".into());
        let mut inner = sup.inner.lock().unwrap();
        // Long-healthy child: spawn time far past the deadline.
        inner.child = Some(Command::new("true").spawn().unwrap());
        inner.child_since = Some(Instant::now() - STARTUP_DEADLINE - Duration::from_secs(3600));
        inner.startup_warned = true;
        inner.note_healthy();
        // One Down probe right after must not read as wedged.
        assert!(inner.child_since.unwrap().elapsed() < STARTUP_WARN);
        assert!(!inner.startup_warned);
        let mut child = inner.child.take().unwrap();
        let _ = child.wait();
        // Adopted external gateway: no child, clock untouched.
        inner.child_since = None;
        inner.note_healthy();
        assert_eq!(inner.child_since, None);
    }

    #[test]
    fn download_destination_never_overwrites_or_escapes() {
        let dir = std::env::temp_dir().join(format!("omniroute-dl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(unique_download_path(&dir, "export.json"), dir.join("export.json"));
        std::fs::write(dir.join("export.json"), b"x").unwrap();
        assert_eq!(
            unique_download_path(&dir, "export.json"),
            dir.join("export (1).json")
        );
        assert_eq!(
            unique_download_path(&dir, "../../etc/passwd"),
            dir.join("passwd")
        );
        assert_eq!(unique_download_path(&dir, ".."), dir.join("omniroute-download"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn wait_within_bounds_a_child_that_will_not_die() {
        // A live child that ignores the wait: wait_within must give
        // up at its timeout instead of blocking quit forever (the
        // old child.wait() after SIGKILL had no bound at all).
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let started = Instant::now();
        assert!(!wait_within(&mut child, Duration::from_millis(50)));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "wait_within overran its bound: {:?}",
            started.elapsed()
        );
        // Once killed, the same helper observes the exit promptly.
        child.kill().unwrap();
        assert!(wait_within(&mut child, Duration::from_secs(5)));
        // An already-exiting child is observed, not timed out.
        let mut done = Command::new("true").spawn().unwrap();
        assert!(wait_within(&mut done, Duration::from_secs(5)));
    }

    #[cfg(unix)]
    #[test]
    fn reap_in_background_waits_instead_of_dropping_a_zombie() {
        // The regression: open_external dropped its Child, so the
        // exited opener stayed a zombie until the shell exited.
        // Joining the reaper must observe the exit status, which
        // only a real wait() can produce.
        let child = Command::new("true").spawn().unwrap();
        let status = reap_in_background(child).join().unwrap().unwrap();
        assert!(status.success());
        // A still-running child is waited on, not abandoned: the
        // join returns only after it exits on its own.
        let child = Command::new("sleep").arg("1").spawn().unwrap();
        let started = Instant::now();
        let status = reap_in_background(child).join().unwrap().unwrap();
        assert!(status.success());
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "reaper returned before the child exited: {:?}",
            started.elapsed()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pdeathsig_arms_before_rechecking_parent() {
        use std::cell::RefCell;
        let order = RefCell::new(Vec::new());
        // Shell still the parent: prepare, arm, re-check passes.
        let result = arm_pdeathsig_with(
            4242,
            || {
                order.borrow_mut().push("prepare");
                Ok(())
            },
            || {
                order.borrow_mut().push("arm");
                Ok(())
            },
            || {
                order.borrow_mut().push("ppid");
                4242
            },
        );
        assert!(result.is_ok());
        assert_eq!(*order.borrow(), vec!["prepare", "arm", "ppid"]);
        // Shell died before or while arming: the child was
        // reparented, so the re-check bails instead of exec-ing an
        // orphan. Prepare/arm still ran first -- that ordering
        // is what makes bail-or-SIGTERM exhaustive.
        order.borrow_mut().clear();
        let result = arm_pdeathsig_with(
            4242,
            || {
                order.borrow_mut().push("prepare");
                Ok(())
            },
            || {
                order.borrow_mut().push("arm");
                Ok(())
            },
            || {
                order.borrow_mut().push("ppid");
                1
            },
        );
        assert_eq!(result.unwrap_err().raw_os_error(), Some(1));
        assert_eq!(*order.borrow(), vec!["prepare", "arm", "ppid"]);
        // Arm failure fails closed: error propagates, parent check
        // is never reached, spawn must not proceed unprotected.
        order.borrow_mut().clear();
        let result = arm_pdeathsig_with(
            4242,
            || {
                order.borrow_mut().push("prepare");
                Ok(())
            },
            || {
                order.borrow_mut().push("arm");
                Err(std::io::Error::from_raw_os_error(22))
            },
            || {
                order.borrow_mut().push("ppid");
                4242
            },
        );
        assert_eq!(result.unwrap_err().raw_os_error(), Some(22));
        assert_eq!(*order.borrow(), vec!["prepare", "arm"]);
        // Prepare failure also fails closed: never arm a death
        // signal an inherited SIG_IGN would discard.
        order.borrow_mut().clear();
        let result = arm_pdeathsig_with(
            4242,
            || {
                order.borrow_mut().push("prepare");
                Err(std::io::Error::from_raw_os_error(22))
            },
            || {
                order.borrow_mut().push("arm");
                Ok(())
            },
            || {
                order.borrow_mut().push("ppid");
                4242
            },
        );
        assert_eq!(result.unwrap_err().raw_os_error(), Some(22));
        assert_eq!(*order.borrow(), vec!["prepare"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pre_exec_dispositions_cover_every_gateway_signal() {
        // SIGTERM/SIGINT default so they act before the gateway's
        // handlers register; SIGHUP ignored so it cannot kill in
        // that window (the gateway logs and ignores it). A signal
        // the gateway handles but this list omits would keep
        // whatever disposition the shell happened to inherit.
        assert_eq!(PRE_EXEC_SIGNAL_DISPOSITIONS, [(15, 0), (2, 0), (1, 1)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pdeathsig_spawn_succeeds_for_live_parent_and_bails_for_dead_one() {
        // Live parent: this process parents the child, pre_exec
        // arms and the re-check passes.
        let mut cmd = Command::new("true");
        set_pdeathsig(&mut cmd);
        assert!(cmd.spawn().unwrap().wait().unwrap().success());
        // No such parent: the re-check sees a different ppid and
        // pre_exec bails, so spawn errors instead of exec-ing a
        // child whose death signal watches the wrong process.
        let mut cmd = Command::new("true");
        set_pdeathsig_for(&mut cmd, i32::MAX);
        assert!(cmd.spawn().is_err());
    }
}
