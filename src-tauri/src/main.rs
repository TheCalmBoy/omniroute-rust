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
//! - close window hides to tray; Quit from tray really quits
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
/// Total budget for one health probe, connect through header block.
/// A drip-feeding peer cannot stretch this: the read timeout is the
/// remaining budget, recomputed before every read.
const PROBE_DEADLINE: Duration = Duration::from_millis(1200);
/// Dashboard navigation that never finishes loading is retried.
const NAV_PENDING_TIMEOUT: Duration = Duration::from_secs(15);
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
    match cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(_) => {}
        Err(e) => eprintln!("[omniroute-gui] cannot open {url} in system browser: {e}"),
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
    if stream.write_all(req.as_bytes()).is_err() {
        return Probe::Foreign;
    }
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let _ = stream.set_read_timeout(Some(remaining));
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
                if Command::new("kill")
                    .arg("-TERM")
                    .arg(child.id().to_string())
                    .status()
                    .is_err()
                {
                    eprintln!("[omniroute-gui] kill -TERM {} failed", child.id());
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
                let deadline = Instant::now() + grace;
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

/// PR_SET_PDEATHSIG=SIGTERM for the gateway child (Linux). The ppid
/// check closes the race where the shell dies between fork and prctl.
#[cfg(target_os = "linux")]
fn set_pdeathsig(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    let shell_pid = std::process::id() as i32;
    unsafe {
        cmd.pre_exec(move || {
            extern "C" {
                fn prctl(option: i32, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> i32;
                fn getppid() -> i32;
            }
            if getppid() != shell_pid {
                return Err(std::io::Error::from_raw_os_error(1));
            }
            // PR_SET_PDEATHSIG = 1, SIGTERM = 15.
            if prctl(1, 15, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Supervisor loop: keep a healthy gateway on the port, navigate the
/// window to the dashboard once it answers, restart on crash (capped).
fn supervise(
    app: tauri::AppHandle,
    sup: Arc<Supervisor>,
    status_item: MenuItem<tauri::Wry>,
    restart_item: MenuItem<tauri::Wry>,
    tray: Option<TrayIcon<tauri::Wry>>,
) {
    let mut last_status = String::new();
    let mut last_splash_status = String::new();
    let mut last_splash_nav = String::new();
    let mut last_restart_label = String::new();
    let mut last_restart_enabled: Option<bool> = None;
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

        let has_child = sup.inner.lock().unwrap().child.is_some();
        let probe = probe(sup.port);
        if matches!(probe, Probe::Foreign) && !has_child {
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
        } else if let Probe::Ours {
            instance_id,
            version,
        } = probe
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
                let pending_stale = inner
                    .nav_pending_since
                    .is_some_and(|t| t.elapsed() > NAV_PENDING_TIMEOUT);
                if inner.navigated || (inner.nav_pending_since.is_some() && !pending_stale) {
                    false
                } else {
                    inner.nav_pending_since = Some(Instant::now());
                    true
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
        } else if has_child {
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
        } else {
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
            let _ = status_item.set_text(&line);
            if let Some(tray) = &tray {
                // Tooltip carries the full truth where the platform
                // supports it (Linux appindicator ignores tooltips);
                // the short title word shows beside the icon there.
                let _ = tray.set_tooltip(Some(format!("OmniRoute — {line}")));
                let _ = tray.set_title(tray_title(&status));
            }
            if !needs_splash(&status) {
                last_splash_nav.clear();
            }
            last_status = status.clone();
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
        if restart_label != last_restart_label {
            let _ = restart_item.set_text(&restart_label);
            last_restart_label = restart_label;
        }
        if last_restart_enabled != Some(restart_enabled) {
            let _ = restart_item.set_enabled(restart_enabled);
            last_restart_enabled = Some(restart_enabled);
        }
        // Splash mirrors tray truth: a dead dashboard (stopped latch,
        // crash cap, foreign owner, wedged) goes back to the splash,
        // and the splash text is the same status line as the tray.
        let (navigated, splash_loaded) = {
            let inner = sup.inner.lock().unwrap();
            (inner.navigated, inner.splash_loaded)
        };
        // Keyed on splash_loaded, not navigated: several paths clear
        // navigated before this sync, and the dashboard page is
        // still what is on screen. Navigate once per status entry.
        if needs_splash(&status) && !splash_loaded && last_splash_nav != status {
            if let Some(win) = app.get_webview_window("main") {
                match "tauri://localhost/index.html".parse() {
                    Ok(url) => {
                        if let Err(e) = win.navigate(url) {
                            eprintln!("[omniroute-gui] navigate to splash failed: {e}");
                        }
                    }
                    Err(e) => eprintln!("[omniroute-gui] splash url invalid: {e}"),
                }
            }
            let mut inner = sup.inner.lock().unwrap();
            inner.navigated = false;
            inner.nav_pending_since = None;
            inner.splash_loaded = false;
            last_splash_nav = status.clone();
            last_splash_status.clear();
        } else if !navigated && splash_loaded && last_splash_status != status {
            if let Some(win) = app.get_webview_window("main") {
                let js = format!(
                    "window.__omnirouteStatus && window.__omnirouteStatus({}, {});",
                    js_string(&format!("Server: 127.0.0.1:{} · {status}", sup.port)),
                    js_string(splash_hint(&status)),
                );
                if win.eval(js).is_ok() {
                    last_splash_status = status.clone();
                }
            }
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
            let sup_nav = sup_setup.clone();
            let sup_new_window = sup_setup.clone();
            let app_new_window = app.handle().clone();
            // Pin the webview data directory explicitly (the app
            // local data dir, Tauri's Linux default) so cookies and
            // localStorage — the dashboard's 7-day session cookie —
            // persist across GUI restarts by construction, not by
            // framework-default luck. Note the other half: sessions
            // are server-side state, so restarting a shell-owned
            // gateway still invalidates them until the gateway
            // persists sessions; an adopted/external gateway keeps
            // the session across a GUI restart.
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
            let mut win_builder =
                WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                    .title("OmniRoute")
                    .inner_size(1280.0, 840.0)
                    .min_inner_size(900.0, 600.0)
                    .background_color(tauri::window::Color(20, 18, 16, 255))
                    .visible(!hidden);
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
                    // those links are dead. External URLs go to the
                    // system browser, gateway URLs load in the main
                    // window, anything else is denied. Never open a
                    // second webview with native access.
                    match classify_url(url.scheme(), url.host_str(), url.port(), sup_new_window.port)
                    {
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
                        // Only dashboard exports: blob/data URLs the
                        // page generated, or the gateway origin. A
                        // download from anywhere else is denied.
                        let allowed = matches!(url.scheme(), "blob" | "data")
                            || classify_url(url.scheme(), url.host_str(), url.port(), port)
                                == NavAction::InWindow;
                        if !allowed {
                            eprintln!("[omniroute-gui] denied download from {url}");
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
                        eprintln!(
                            "[omniroute-gui] downloading to {}",
                            destination.display()
                        );
                        true
                    }
                    DownloadEvent::Finished { url, path, success } => {
                        if success {
                            eprintln!(
                                "[omniroute-gui] download finished: {}",
                                path.as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_else(|| url.to_string())
                            );
                        } else {
                            eprintln!("[omniroute-gui] download failed: {url}");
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
                        inner.nav_pending_since = None;
                    } else if matches!(payload.url().scheme(), "tauri" | "about") {
                        // Splash is up: supervisor status evals land now.
                        let mut inner = sup_nav.inner.lock().unwrap();
                        inner.splash_loaded = true;
                        inner.navigated = false;
                        inner.nav_pending_since = None;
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
            let autostart_on = match app.autolaunch().is_enabled() {
                Ok(on) => on,
                Err(e) => {
                    eprintln!("[omniroute-gui] cannot read autostart state: {e}");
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
                        let result = if now_on {
                            launcher.disable()
                        } else {
                            launcher.enable()
                        };
                        if let Err(e) = result {
                            eprintln!("[omniroute-gui] autostart toggle failed: {e}");
                        }
                        // The checkmark shows the real state, re-read
                        // after the toggle — never the hoped-for one.
                        let actual = launcher.is_enabled().unwrap_or(now_on);
                        let _ = autostart_item_tray.set_checked(actual);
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
                supervise(app_handle, sup_setup, status_item, restart_item, tray_icon)
            });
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
    fn r30f_version_long_carries_build_id() {
        assert!(VERSION_LONG.starts_with(concat!(env!("CARGO_PKG_VERSION"), "+")));
        assert!(VERSION_LONG.len() > env!("CARGO_PKG_VERSION").len() + 1);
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
}
