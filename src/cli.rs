//! CLI implementation (parity: `bin/omniroute.mjs` + `bin/cli/commands/*`).
//! Subcommands: serve (default), status, stop, models, providers, combos,
//! doctor. Output: human table or `--output json`.

use crate::config::{resolve_data_dir, Config};
use anyhow::{anyhow, Context};
use std::path::PathBuf;
use std::time::Duration;

pub fn pid_file() -> PathBuf {
    resolve_data_dir().join("omniroute.pid")
}

fn read_pid() -> Option<i32> {
    read_pid_record().map(|r| r.pid)
}

struct PidRecord {
    pid: i32,
    start_ticks: Option<u64>,
    exe: Option<String>,
    port: Option<u16>,
    /// Bind host the running gateway was started with, so `doctor`
    /// can judge the actual `--host` bind instead of only the
    /// config/env value it can see.
    host: Option<String>,
    instance: Option<String>,
    stop_token: Option<String>,
}

fn parse_pid_record(text: &str) -> Option<PidRecord> {
    let mut lines = text.lines();
    let first = lines.next()?;
    let mut parts = first.splitn(3, char::is_whitespace);
    let pid: i32 = parts.next()?.trim().parse().ok()?;
    let start_ticks = parts.next().and_then(|v| v.trim().parse().ok());
    let exe = parts
        .next()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let mut record = PidRecord {
        pid,
        start_ticks,
        exe,
        port: None,
        host: None,
        instance: None,
        stop_token: None,
    };
    for line in lines {
        for field in line.split_whitespace() {
            if let Some((key, value)) = field.split_once('=') {
                match key {
                    "port" => record.port = value.parse().ok(),
                    "host" => record.host = Some(value.to_string()),
                    "instance" => record.instance = Some(value.to_string()),
                    "stop_token" => record.stop_token = Some(value.to_string()),
                    _ => {}
                }
            }
        }
    }
    Some(record)
}

fn read_pid_record() -> Option<PidRecord> {
    parse_pid_record(&crate::read_regular_file_to_string(&pid_file()).ok()?)
}

fn proc_start_ticks(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm may contain spaces/parens; fields after the last ')' start at 3.
    let rest = stat.rsplit_once(')')?.1;
    rest.split_whitespace().nth(19)?.parse().ok()
}

fn proc_argv(pid: i32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    Some(
        raw.split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect(),
    )
}

fn cmdline_matches(argv: &[String], exe: Option<&str>) -> bool {
    let Some(argv0) = argv.first() else {
        return false;
    };
    if let Some(exe) = exe.filter(|e| !e.is_empty()) {
        return argv0 == exe;
    }
    let base = argv0.rsplit(['/', '\\']).next().unwrap_or(argv0);
    matches!(base, "omniroute" | "omniroute-rust")
}

/// Identity check before signalling: pid must be >1, alive, start-time
/// must match the pidfile record (pid reuse), and the cmdline must look
/// like this gateway. A planted pidfile naming an innocent process is
/// refused, never SIGTERMed.
fn verify_pid_identity(record: &PidRecord) -> Result<(), String> {
    if record.pid <= 1 {
        return Err(format!(
            "refusing to signal pid {} from pidfile (invalid pid)",
            record.pid
        ));
    }
    if !pid_alive(record.pid) {
        return Err(format!("process {} not running", record.pid));
    }
    #[cfg(target_os = "linux")]
    {
        let expected = record.start_ticks.filter(|ticks| *ticks > 0).ok_or_else(|| {
            format!(
                "pidfile for pid {} has no start time (legacy record); refusing to signal — use the dashboard service stop or verify the pid manually",
                record.pid
            )
        })?;
        match proc_start_ticks(record.pid) {
            Some(actual) if actual == expected => {}
            _ => {
                return Err(format!(
                    "pid {} start time does not match pidfile (pid reused?); refusing to signal",
                    record.pid
                ))
            }
        }
        let argv = proc_argv(record.pid).unwrap_or_default();
        if !cmdline_matches(&argv, record.exe.as_deref()) {
            return Err(format!(
                "pid {} argv0 does not match the pidfile executable; refusing to signal",
                record.pid
            ));
        }
        return Ok(());
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(format!(
            "cannot verify pid {} identity on this platform; refusing to signal it — use `omniroute stop` with a current pidfile (stop token) or the dashboard service stop",
            record.pid
        ))
    }
}

fn write_pid_file(port: u16, host: &str, stop_token: &str) {
    let pid = std::process::id();
    let start = proc_start_ticks(pid as i32).unwrap_or(0);
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let instance = crate::server::health::instance_id();
    if let Err(error) = crate::write_secret_file(
        &pid_file(),
        &format!("{pid} {start} {exe}\nport={port} host={host} instance={instance} stop_token={stop_token}\n"),
    ) {
        eprintln!("warning: failed to write pid file: {error}");
    }
}

fn remove_own_pid_file() {
    if read_pid() == Some(std::process::id() as i32) {
        let _ = std::fs::remove_file(pid_file());
    }
}

/// Exclusive data-dir lock held for the serve lifetime: a second
/// instance on the same data dir refuses instead of clobbering the
/// pidfile and silently losing updates.
struct DataDirLock {
    _file: std::fs::File,
    #[cfg(unix)]
    _dir: std::fs::File,
}

fn acquire_data_dir_lock(data_dir: &std::path::Path) -> anyhow::Result<DataDirLock> {
    crate::ensure_private_dir(data_dir)
        .with_context(|| format!("creating data dir {}", data_dir.display()))?;
    let path = data_dir.join(".omniroute.lock");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let file = options.open(&path).map_err(|e| {
        anyhow!(
            "another omniroute instance may already be using data dir {} (opening data-dir lock {}: {e}); refusing to start a second one",
            data_dir.display(),
            path.display()
        )
    })?;
    #[cfg(not(any(unix, windows)))]
    {
        return Err(anyhow!(
            "data-dir locking is not supported on this platform; refusing to start without it"
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        extern "C" {
            fn flock(fd: i32, operation: i32) -> i32;
        }
        const LOCK_EX: i32 = 2;
        const LOCK_NB: i32 = 4;
        if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
            return Err(anyhow!(
                "another omniroute instance is already using data dir {}; refusing to start a second one",
                data_dir.display()
            ));
        }
        // The lock file alone is one `unlink` from split-brain: a
        // cleanup script deleting .omniroute.lock let a second
        // instance create a fresh inode and flock that (GAP6 G5).
        // Also flock the directory itself — unlinking the lock
        // file cannot detach that — and verify the locked file is
        // still the path's inode (replaced between open and flock).
        use std::os::unix::fs::MetadataExt;
        let dir_file = std::fs::File::open(data_dir).map_err(|e| {
            anyhow!("opening data dir {} for locking: {e}", data_dir.display())
        })?;
        if unsafe { flock(dir_file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
            return Err(anyhow!(
                "another omniroute instance is already using data dir {}; refusing to start a second one",
                data_dir.display()
            ));
        }
        let fd_meta = file.metadata().ok();
        let path_meta = std::fs::metadata(&path).ok();
        let same_inode = match (&fd_meta, &path_meta) {
            (Some(a), Some(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        };
        if !same_inode {
            return Err(anyhow!(
                "data-dir lock {} was replaced while starting; refusing to start a second instance on {}",
                path.display(),
                data_dir.display()
            ));
        }
        Ok(DataDirLock { _file: file, _dir: dir_file })
    }
    #[cfg(not(unix))]
    Ok(DataDirLock { _file: file })
}

#[cfg(windows)]
fn pid_alive(pid: i32) -> bool {
    if pid <= 0 { return false; }
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output().map(|out| String::from_utf8_lossy(&out.stdout)
            .lines().any(|line| line.split(',').nth(1) == Some(format!("\"{pid}\"").as_str())))
        .unwrap_or(false)
}

/// Process state letter from a `/proc/<pid>/stat` line (field 3,
/// the first token after the parenthesised comm).
#[cfg(any(target_os = "linux", test))]
fn proc_state_from_stat(stat: &str) -> Option<char> {
    stat.rsplit_once(')')?.1.trim_start().chars().next()
}

#[cfg(target_os = "linux")]
fn proc_is_zombie(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| proc_state_from_stat(&stat))
        // Z = zombie (exited, parent has not reaped), X/x = dead.
        // `kill -0` succeeds for a zombie, so an idle gateway
        // started from a shell/Tauri parent that never wait()ed
        // made `omniroute stop` wait the full grace and then
        // false-fail "still running" on a process that had
        // already exited cleanly.
        .is_some_and(|state| matches!(state, 'Z' | 'X' | 'x'))
}

#[cfg(not(windows))]
fn pid_alive(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    if proc_is_zombie(pid) {
        return false;
    }
    // signal 0 checks existence without side effects
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Is the pidfile's process still the one running? Alive, not a
/// zombie, and (where the record carries it) the same start time:
/// a pid reused by an unrelated process during the stop wait is
/// the gateway having stopped, not the gateway still running.
fn pid_still_ours(record: &PidRecord) -> bool {
    if !pid_alive(record.pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    if let Some(expected) = record.start_ticks.filter(|ticks| *ticks > 0) {
        return proc_start_ticks(record.pid) == Some(expected);
    }
    true
}

/// Startup security warnings: no inference key yet, an env-pinned
/// dashboard password, and the default password on a shared bind —
/// the operator hears about each at boot, not after an incident.
pub fn startup_security_warnings(
    host: &str,
    has_master_key: bool,
    has_enabled_api_keys: bool,
    using_default_password: bool,
    password_env_pinned: bool,
) -> Vec<String> {
    let loopback_bind = crate::is_loopback_bind_host(host);
    let mut warnings = Vec::new();
    if !has_master_key && !has_enabled_api_keys {
        warnings.push(
            "no API key configured: inference is refused until you create an API key on the dashboard API keys page or set OMNIROUTE_API_KEY (16+ random chars); loopback dashboard login still works".to_string(),
        );
    }
    if password_env_pinned {
        warnings.push(
            "OMNIROUTE_ADMIN_PASSWORD is set: it re-pins the dashboard password on every restart, overriding any password changed in Settings, and verifying the pin costs a full password-hash check that adds roughly two seconds to every restart — remove it from the environment/unit file after first boot if that is not deliberate; the password itself stays set".to_string(),
        );
    }
    if using_default_password && !loopback_bind {
        warnings.push(format!(
            "dashboard still uses the default CHANGEME password on non-loopback bind {host}: remote default-password login is refused, but change it (Settings, OMNIROUTE_ADMIN_PASSWORD, or `omniroute reset-password`)"
        ));
    }
    warnings
}

/// Proxy environment variables present at boot. Every HTTP client
/// in the gateway is built `.no_proxy()` (an inherited proxy must
/// never silently carry credentialed upstream traffic), so an
/// operator who set `HTTPS_PROXY` expecting egress through it gets
/// direct dials instead — say so at boot. Names only: values may
/// embed proxy credentials and are never logged.
pub fn ignored_proxy_env_warning(present: &[&str]) -> Option<String> {
    if present.is_empty() {
        return None;
    }
    Some(format!(
        "{} set in the environment but ignored: this gateway never inherits a proxy from the environment (direct egress unless a proxy is configured in the dashboard); unset it or configure the proxy there",
        present.join(", ")
    ))
}

/// Bind the configured host. `localhost` binds BOTH loopback
/// families explicitly: resolving it and taking the first result
/// silently bound IPv6-only on dual-stack hosts, refusing the
/// documented `127.0.0.1` address with a cheerful log line. A
/// family that cannot bind (e.g. IPv6 disabled) is warned about,
/// never silent; both failing is an error. Any other host binds
/// exactly as named — no widening to sibling addresses.
async fn bind_listeners(
    host: &str,
    port: u16,
) -> anyhow::Result<Vec<tokio::net::TcpListener>> {
    if host.trim().trim_end_matches('.').eq_ignore_ascii_case("localhost") {
        let mut listeners = Vec::new();
        let mut errors = Vec::new();
        for ip in [
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        ] {
            match tokio::net::TcpListener::bind((ip, port)).await {
                Ok(listener) => listeners.push(listener),
                Err(e) => errors.push(format!("{ip}: {e}")),
            }
        }
        if listeners.is_empty() {
            return Err(anyhow!(
                "bind localhost:{port} failed on both loopback families ({})",
                errors.join("; ")
            ));
        }
        for error in &errors {
            tracing::warn!(
                "bind localhost:{port}: one loopback family unavailable ({error}); serving on the other only"
            );
        }
        return Ok(listeners);
    }
    let addr = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .context(format!("bind {addr}"))?;
    Ok(vec![listener])
}

/// `serve` — start the gateway in the foreground (records a pidfile).
pub async fn serve(
    port: Option<u16>,
    host: Option<String>,
    api_key: Option<String>,
) -> anyhow::Result<()> {
    // Register signal handlers FIRST, before lock/bind/pidfile/init:
    // a SIGTERM during startup used to hit the default disposition
    // (exit -15, stale pidfile) because the coordinator only spawned
    // after listening. Registered streams buffer the signal; the
    // coordinator below drains on it as soon as it starts.
    let mut early_signals = EarlySignals::register();
    let mut config = Config::load(port).context("loading config")?;
    if let Some(h) = host {
        config.host = h;
    }
    if let Some(key) = crate::config::usable_master_key(api_key) {
        // `serve --api-key` must actually close inference (it was parsed
        // globally and ignored, leaving inference open). The argv
        // visibility warning lives in main, which can tell argv from
        // the OMNIROUTE_API_KEY env fill clap merges into this value:
        // warning here told env users to do what they already did.
        config.api_key = Some(key);
    }
    // Data-dir lock + bind BEFORE any state side effects (auth rewrite,
    // history restore, background jobs): a second instance or a port
    // conflict must fail without touching the running gateway's state.
    let _data_dir_lock = acquire_data_dir_lock(&config.data_dir)?;
    let listeners = bind_listeners(&config.host, config.port).await?;
    let bound_addrs = listeners
        .iter()
        .filter_map(|l| l.local_addr().ok())
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let stop_token = crate::server::security::random_id(64);
    crate::service_control::set_stop_token(Some(stop_token.clone()));
    write_pid_file(config.port, &config.host, &stop_token);
    // OAuth clients are read before background tasks start.
    // API-key-only users do not need subscription OAuth clients.
    let clients = crate::oauth::OAuthClientConfig::from_env();
    let connections = crate::server::providers_admin::ProviderConnectionStore::new(&config.data_dir);
    // Provenance, up front: which data dir this process owns and how
    // many provider accounts it loaded from there. A fresh install
    // logs zero — anything else came from that directory, not from a
    // seed, the catalog, or the package.
    tracing::info!(
        data_dir = %config.data_dir.display(),
        connections = connections.all_unmasked().len(),
        "data dir resolved"
    );
    // A stored enabled OAuth connection whose client env var is
    // missing degrades that one provider; it must not refuse the
    // whole boot (the write-time gate now prevents creating one,
    // but restores/imports/older stores can still carry it).
    for warning in clients.boot_warnings(&connections.all_unmasked()) {
        tracing::warn!("[OAUTH] {warning}");
        eprintln!("[OAUTH] WARNING: {warning}");
    }
    std::fs::create_dir_all(&config.data_dir).ok();
    // Model capabilities: load the on-disk catalog (or the built-in snapshot),
    // then keep it fresh in the background.
    let (catalog_models, from_disk) =
        crate::model_catalog::bootstrap(&config.data_dir);
    tracing::info!(
        "model catalog: {catalog_models} model ids{}",
        if from_disk { " (cached)" } else { " (built-in snapshot)" }
    );
    if config.model_catalog_auto_update {
        crate::model_catalog::spawn_background(
            config.data_dir.clone(),
            config.model_catalog_ttl_hours,
            config.model_catalog_url.clone(),
        );
    }
    // Artificial Analysis quality data (opt-in): load the persisted
    // snapshot so decision routing scores immediately, then revalidate
    // daily in the background under the persisted request cap. No key
    // configured = no fetch and no scoring change.
    if let Some(aa_key) = config.aa_api_key.clone() {
        let aa_cached = crate::aa_quality::bootstrap(&config.data_dir);
        tracing::info!(
            "artificial analysis quality: {aa_cached} cached models{}",
            if config.aa_auto_update { "; daily revalidation on" } else { "; auto-update off" }
        );
        if config.aa_auto_update {
            crate::aa_quality::spawn_background(config.data_dir.clone(), aa_key);
        }
    }
    // Free-provider catalog sync (phase 3, opt-in): the job checks the
    // persisted opt-in hourly and only ever stages a diff preview for
    // operator review; while off it fetches nothing.
    crate::free_catalog_sync::spawn_background(
        config.data_dir.clone(),
        config.free_catalog_sync_url.clone(),
    );
    // OpenCode Zen built-in free lane: opt-in only. Resolve the verdict
    // BEFORE any dial — a fresh install must not contact opencode.ai at
    // boot. The roster snapshot is local disk (no egress); the background
    // loop itself checks the gate before every fetch, so a dashboard
    // opt-in starts discovery without a restart.
    let free_cached = crate::opencode_free::bootstrap(&config.data_dir);
    let boot_settings =
        crate::server::settings_store::SettingsStore::new(&config.data_dir).load();
    let boot_opt_in = crate::opencode_free::resolve_opt_in(
        config.opencode_free_enabled,
        boot_settings.free_lane.enabled,
        crate::opencode_free::prior_use_evidence(
            &config.data_dir,
            &config.opencode_free_session_memo_file,
        ),
    );
    crate::opencode_free::set_background_enabled(
        boot_opt_in.enabled && config.opencode_free_auto_update,
    );
    if boot_opt_in.enabled {
        tracing::info!(
            "opencode free lane: enabled ({}); {} cached ids{}",
            boot_opt_in.source,
            free_cached,
            if config.opencode_free_auto_update {
                "; refreshing the live directory"
            } else {
                "; auto-update off"
            }
        );
    } else {
        tracing::info!(
            "opencode free lane: disabled (built-in lane not opted in); not contacting opencode.ai — enable free_lane.enabled in settings or set OMNIROUTE_OPENCODE_FREE_ENABLED=true"
        );
    }
    if config.opencode_free_auto_update {
        crate::opencode_free::spawn_background(
            config.data_dir.clone(),
            config.opencode_free_url.clone(),
            config.opencode_free_ttl_seconds,
        );
    }
    // Free-lane budget: resume the persisted UTC-day counters (managed accounts
    // and the anonymous credential) so a restart does not re-spend a window, and
    // keep them flushed while the gateway runs.
    let free_budget_buckets = crate::opencode_free_budget::bootstrap(&config.data_dir);
    if free_budget_buckets > 0 {
        tracing::info!(
            "opencode free lane: resumed {free_budget_buckets} budget bucket(s)"
        );
    }
    crate::opencode_free_budget::spawn_background(config.data_dir.clone());
    // Session memo/warm set: a restart must keep reusing the `ses_` ids the
    // upstream already accepts instead of minting a fresh (now refused) one per
    // conversation.
    let session_file = config.opencode_free_session_memo_file.clone();
    let free_sessions_cached =
        crate::opencode_free::bootstrap_sessions(&config.data_dir, &session_file);
    if free_sessions_cached > 0 {
        tracing::info!(
            "opencode free lane: resumed {free_sessions_cached} memoized session(s)"
        );
    }
    crate::opencode_free::spawn_session_saver(config.data_dir.clone(), session_file);
    let mut state = crate::state::AppState::new(config);
    state.oauth = crate::oauth::OAuthRuntime::with_clients(clients);
    let state = std::sync::Arc::new(state);
    // OpenCode Go subscription quota: read the provider's own usage endpoint so
    // routing can step over an exhausted window instead of collecting 429s.
    if state.config.opencode_quota_auto_update {
        crate::opencode_quota::spawn_background(state.clone(), state.config.opencode_quota_ttl_seconds);
    }
    // Upstream quota (Cloudflare neurons etc.): ask the provider itself
    // how much is left, for the dashboard and selection headroom.
    crate::upstream_quota::spawn_background(state.clone(), 900);
    // Provider connection models sync: keep `synced_models` fresh from upstream /models.
    if state.config.provider_sync_auto_update {
        crate::provider_sync::spawn_background(state.clone(), state.config.provider_sync_ttl_seconds);
    }
    let proxy_env: Vec<&str> = [
        "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY",
        "http_proxy", "https_proxy", "all_proxy",
    ]
    .into_iter()
    .filter(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty()))
    .collect();
    if let Some(warning) = ignored_proxy_env_warning(&proxy_env) {
        tracing::warn!("[SECURITY] {warning}");
    }
    for warning in startup_security_warnings(
        &state.config.host,
        state.config.api_key.as_deref().is_some_and(crate::config::is_usable_master_key),
        state
            .api_keys
            .list()
            .iter()
            .any(|k| k.is_active_at(crate::server::security::now_ms())),
        state.auth.is_default_password(),
        state.config.admin_password.is_some(),
    ) {
        tracing::warn!("[SECURITY] {warning}");
    }
    // Periodic flush bounds crash rollback of dirty counters/spend
    // (shutdown flush alone loses everything since boot on SIGKILL).
    {
        let flush_state = state.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            tick.tick().await;
            loop {
                tick.tick().await;
                flush_state.flush_persisted_state();
                collect_allocator_if_retained();
            }
        });
    }
    let app = crate::server::build_router(state.clone());
    tracing::info!("omniroute-rust v{} listening on http://{} (bind {})", crate::VERSION_LONG, bound_addrs, state.config.host);
    sd_notify_ready();
    spawn_watchdog_pings();
    // SIGTERM/SIGINT and dashboard Restart/Shutdown share one graceful
    // path: stop accepting, drain in-flight requests for up to the grace
    // period, then force-close whatever is left (a long-lived SSE stream
    // must not hang shutdown until the supervisor SIGKILLs us and the
    // flush below never runs). A second signal/action forces immediate
    // exit. Contract: catchup/TAURI-HEALTH-CONTRACT.md.
    let grace = shutdown_grace();
    let (graceful_tx, graceful_rx) = tokio::sync::oneshot::channel::<()>();
    let (drain_tx, drain_rx) = tokio::sync::oneshot::channel::<()>();
    let (force_tx, force_rx) = tokio::sync::oneshot::channel::<()>();
    // Capture the binary path now: after a package upgrade replaces the
    // running binary, /proc/self/exe reports "<path> (deleted)" and a
    // late current_exe() can hand back that unusable string. The path
    // itself then points at the upgraded binary, which is what restart
    // should exec.
    let exe_path = std::env::current_exe().ok().map(|p| {
        let s = p.to_string_lossy();
        PathBuf::from(s.strip_suffix(" (deleted)").unwrap_or(&s[..]).to_owned())
    });
    let requested_action = std::sync::Arc::new(std::sync::Mutex::new(
        None::<crate::service_control::ServiceAction>,
    ));
    // SIGHUP is registered with the early signals at serve() entry.
    let coordinator_action = requested_action.clone();
    let mut control_rx = crate::service_control::register();
    tokio::spawn(async move {
        let first = tokio::select! {
            _ = early_signals.wait() => None,
            action = control_rx.recv() => action,
        };
        if let Some(action) = first {
            *coordinator_action
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(action);
            tracing::info!(
                ?action,
                "service action requested from dashboard; draining in-flight requests for up to {}s",
                grace.as_secs()
            );
        } else {
            tracing::info!(
                "shutdown signal received; draining in-flight requests for up to {}s",
                grace.as_secs()
            );
        }
        let _ = graceful_tx.send(());
        let _ = drain_tx.send(());
        tokio::select! {
            _ = early_signals.wait() => {},
            _ = control_rx.recv() => {},
        }
        tracing::warn!("second shutdown signal/action; forcing exit now");
        let _ = force_tx.send(());
        // Hold the senders so a dropped channel can never look like a signal.
        std::future::pending::<()>().await;
    });
    let server = serve_with_limits(listeners, app, graceful_rx);
    let (outcome, result) = run_server_with_drain(server, drain_rx, force_rx, grace).await;
    match outcome {
        DrainOutcome::Clean => {
            result.expect("clean outcome carries the server result").context("server run")?;
        }
        DrainOutcome::Forced => {
            tracing::warn!(
                "drain grace elapsed or forced; closing remaining connections and exiting"
            );
        }
    }
    // Flush everything the background savers may not have written yet:
    // history/audit, aggregates, quota and selection usage, free-lane
    // budget and session memo. This is the final state flush the drain
    // grace exists to protect.
    state.flush_persisted_state();
    if let Err(e) = crate::opencode_free_budget::save_disk(&state.config.data_dir) {
        tracing::warn!(error = %e, "failed to persist free-lane budget on shutdown");
    }
    if let Err(e) = crate::opencode_free::save_sessions_disk(
        &state.config.data_dir,
        &state.config.opencode_free_session_memo_file,
    ) {
        tracing::warn!(error = %e, "failed to persist free-lane sessions on shutdown");
    }
    let action = *requested_action
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if action == Some(crate::service_control::ServiceAction::Restart) {
        // Re-exec in place: same PID (supervisors see no crash, systemd
        // sees no failure), same arguments and environment, and a binary
        // upgraded on disk since boot is picked up. The pidfile stays —
        // the new image rewrites it with the same pid.
        tracing::info!("restarting gateway (re-exec)");
        return restart_self(exe_path);
    }
    remove_own_pid_file();
    Ok(())
}

/// Inbound connection cap. A personal gateway serves one operator
/// plus their agent clients; 512 concurrent connections is far above
/// legitimate use (dashboard polls + streaming chats) and bounds FD
/// exhaustion from a slowloris-style flood of partial headers.
const MAX_INBOUND_CONNECTIONS: usize = 512;
/// Deadline for a client to finish sending request headers. Without
/// it, a trickle of partial headers holds connections (and FDs)
/// forever — axum's default serve sets no header timeout.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Serve `app` with an inbound connection cap and a header-read
/// timeout, stopping accept on `graceful` and draining live
/// connections (the caller's drain grace force-closes stragglers by
/// dropping this future).
/// `Type=notify` readiness: one datagram to `$NOTIFY_SOCKET` once
/// bound and routed, so systemd knows serving (not just started).
/// No-op outside systemd; a failed notify is logged, never fatal
/// here (systemd's own timeout is the enforcement).
fn spawn_watchdog_pings() {
    let Some(usec) = std::env::var("WATCHDOG_USEC")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
    else {
        return;
    };
    tokio::spawn(async move {
        let mut tick =
            tokio::time::interval(std::time::Duration::from_micros((usec / 2).max(1)));
        tick.tick().await;
        loop {
            tick.tick().await;
            sd_notify("WATCHDOG=1");
        }
    });
}

fn sd_notify_ready() {
    sd_notify("READY=1");
}

fn sd_notify(state: &str) {
    #[cfg(not(unix))]
    let _ = state;
    #[cfg(unix)]
    {
        let Some(socket) = std::env::var_os("NOTIFY_SOCKET") else {
            return;
        };
        let path = socket.to_string_lossy().into_owned();
        // Abstract-namespace sockets are spelled `@name` in the env;
        // they need a real abstract SocketAddr — a "\0name" path
        // string is rejected for its interior NUL.
        let sent = std::os::unix::net::UnixDatagram::unbound().and_then(|sock| {
            if let Some(name) = path.strip_prefix('@') {
                #[cfg(target_os = "linux")]
                {
                    use std::os::linux::net::SocketAddrExt as _;
                    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
                    sock.send_to_addr(state.as_bytes(), &addr)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "abstract NOTIFY_SOCKET is Linux-only",
                    ))
                }
            } else {
                sock.send_to(state.as_bytes(), &path)
            }
        });
        match sent {
            Ok(_) => tracing::debug!("sd_notify {state} sent"),
            Err(e) => tracing::warn!(error = %e, "sd_notify failed"),
        }
    }
}

async fn serve_with_limits(
    listeners: Vec<tokio::net::TcpListener>,
    app: axum::Router,
    graceful: tokio::sync::oneshot::Receiver<()>,
) -> std::io::Result<()> {
    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_INBOUND_CONNECTIONS));
    // Idle keepalive connections (dashboard polls, the stop client's own
    // pooled socket) must not hold the drain open until the grace timer
    // force-closes them: on shutdown each connection is told to finish
    // its in-flight request and close, instead of waiting for a next
    // request that will never come.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let mut acceptors = tokio::task::JoinSet::new();
    for listener in listeners {
        acceptors.spawn(accept_loop(
            listener,
            app.clone(),
            permits.clone(),
            shutdown_rx.clone(),
        ));
    }
    let _ = graceful.await;
    let _ = shutdown_tx.send(true);
    while acceptors.join_next().await.is_some() {}
    Ok(())
}

async fn accept_loop(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    permits: std::sync::Arc<tokio::sync::Semaphore>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) {
    use tower::ServiceExt as _;
    let mut connections = tokio::task::JoinSet::new();
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let (stream, remote) = match accepted {
                    Ok(pair) => pair,
                    Err(error) => {
                        // Transient accept errors (EMFILE under a flood)
                        // must not kill the gateway: back off briefly
                        // and keep accepting; the cap + header timeout
                        // drain the flood.
                        tracing::warn!(%error, "accept failed; backing off");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                // TCP_NODELAY: a small first SSE frame otherwise waits
                // for the client's ACK — measured ~40ms on loopback,
                // the classic Nagle/delayed-ACK stall.
                let _ = stream.set_nodelay(true);
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    // At cap: refuse immediately rather than queue
                    // unbounded pending sockets in the listen backlog.
                    drop(stream);
                    continue;
                };
                let app = app.clone();
                let mut shutdown_rx = shutdown_rx.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    let service = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                        let app = app.clone();
                        async move {
                            req.extensions_mut()
                                .insert(axum::extract::ConnectInfo(remote));
                            let req = req.map(axum::body::Body::new);
                            app.oneshot(req).await
                        }
                    });
                    // HTTP/1.1 only: the auto builder also spoke
                    // cleartext h2c prior-knowledge on this port —
                    // an untested surface where one connection
                    // (counted once against the cap) carried up to
                    // 200 concurrent streams.
                    let mut builder = hyper::server::conn::http1::Builder::new();
                    builder
                        .timer(hyper_util::rt::TokioTimer::new())
                        .header_read_timeout(HEADER_READ_TIMEOUT)
                        .max_buf_size(64 * 1024);
                    let io = hyper_util::rt::TokioIo::new(stream);
                    let conn = builder.serve_connection(io, service);
                    tokio::pin!(conn);
                    let result = tokio::select! {
                        r = &mut conn => r,
                        _ = async {
                            while !*shutdown_rx.borrow() {
                                if shutdown_rx.changed().await.is_err() { break; }
                            }
                        } => {
                            conn.as_mut().graceful_shutdown();
                            conn.await
                        }
                    };
                    if let Err(error) = result {
                        tracing::debug!(%error, %remote, "connection closed with error");
                    }
                });
            }
        }
        // Reap finished connections so the JoinSet itself stays bounded.
        while connections.try_join_next().is_some() {}
    }
    while connections.join_next().await.is_some() {}
}

/// Replace this process image with a fresh copy of the gateway binary,
/// preserving the original command line. Only returns on failure; the
/// error makes `main` exit non-zero so a supervisor can still restart us.
fn restart_self(exe_path: Option<PathBuf>) -> anyhow::Result<()> {
    let exe = exe_path
        .or_else(|| std::env::current_exe().ok())
        .context("locating gateway binary for restart")?;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(&exe).args(&args).exec();
        Err(err).with_context(|| format!("re-exec {} for restart", exe.display()))
    }
    #[cfg(not(unix))]
    {
        std::process::Command::new(&exe)
            .args(&args)
            .spawn()
            .with_context(|| format!("respawn {} for restart", exe.display()))?;
        Ok(())
    }
}

/// SIGTERM/SIGINT streams registered at `serve()` entry. Tokio
/// signal streams buffer deliveries, so a signal that arrives during
/// startup is observed by the first `wait()` instead of killing the
/// process by default disposition. `wait()` may be called again for
/// the second-signal force-exit.
struct EarlySignals {
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    interrupt: Option<tokio::signal::unix::Signal>,
}

impl EarlySignals {
    fn register() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            // SIGHUP: log and keep serving (no reload semantics);
            // registered early for the same stale-pidfile reason.
            if let Ok(mut hup) = signal(SignalKind::hangup()) {
                tokio::spawn(async move {
                    while hup.recv().await.is_some() {
                        tracing::info!("SIGHUP received; ignoring (no reload semantics)");
                    }
                });
            }
            Self {
                terminate: signal(SignalKind::terminate()).ok(),
                interrupt: signal(SignalKind::interrupt()).ok(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    async fn wait(&mut self) {
        #[cfg(unix)]
        {
            match (&mut self.terminate, &mut self.interrupt) {
                (Some(term), Some(int)) => {
                    tokio::select! {
                        _ = term.recv() => {},
                        _ = int.recv() => {},
                    }
                }
                (Some(term), None) => {
                    term.recv().await;
                }
                (None, Some(int)) => {
                    int.recv().await;
                }
                (None, None) => {
                    let _ = tokio::signal::ctrl_c().await;
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

extern "C" {
    fn mi_collect(force: bool);
}

const ALLOCATOR_COLLECT_RSS_KIB: u64 = 48 * 1024;

fn should_collect_allocator(rss_kib: Option<u64>) -> bool {
    rss_kib.is_none_or(|rss| rss > ALLOCATOR_COLLECT_RSS_KIB)
}

fn collect_allocator_if_retained() {
    #[cfg(target_os = "linux")]
    let rss_kib = std::fs::read_to_string("/proc/self/status").ok().and_then(|text| {
        text.lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
    });
    #[cfg(not(target_os = "linux"))]
    let rss_kib: Option<u64> = None;
    if should_collect_allocator(rss_kib) {
        unsafe { mi_collect(true) }
    }
}

/// How long SIGTERM drain may take before connections are force-closed.
/// Default 10s; `OMNIROUTE_SHUTDOWN_GRACE_SECONDS` overrides (0–60).
/// Supervisors (Tauri shell, systemd) must wait at least this long after
/// SIGTERM before SIGKILL, or the final state flush is lost.
pub fn shutdown_grace() -> Duration {
    parse_shutdown_grace(std::env::var("OMNIROUTE_SHUTDOWN_GRACE_SECONDS").ok().as_deref())
}

fn parse_shutdown_grace(raw: Option<&str>) -> Duration {
    const DEFAULT_SECS: u64 = 10;
    let Some(raw) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Duration::from_secs(DEFAULT_SECS);
    };
    match raw.parse::<u64>() {
        Ok(secs) if secs > 60 => {
            eprintln!(
                "warning: OMNIROUTE_SHUTDOWN_GRACE_SECONDS={raw} exceeds the 60s ceiling; clamped to 60"
            );
            Duration::from_secs(60)
        }
        Ok(secs) => Duration::from_secs(secs),
        Err(_) => {
            eprintln!(
                "warning: OMNIROUTE_SHUTDOWN_GRACE_SECONDS={raw:?} is not a whole number of seconds; using the {DEFAULT_SECS}s default"
            );
            Duration::from_secs(DEFAULT_SECS)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DrainOutcome {
    /// Server finished on its own (all connections drained, or it errored).
    Clean,
    /// Grace elapsed / second signal: caller drops the server and exits.
    Forced,
}

/// Run `server` (already wired with graceful shutdown) until it finishes,
/// the drain grace elapses after `drain_started`, or `force` fires —
/// whichever comes first. On `Forced` the server future is dropped;
/// the caller flushes state and returns from `main`, which closes any
/// connection tasks still running.
async fn run_server_with_drain<S>(
    server: S,
    drain_started: tokio::sync::oneshot::Receiver<()>,
    force: tokio::sync::oneshot::Receiver<()>,
    grace: Duration,
) -> (DrainOutcome, Option<<S as std::future::IntoFuture>::Output>)
where
    S: std::future::IntoFuture,
{
    let server = server.into_future();
    tokio::pin!(server);
    tokio::select! {
        out = &mut server => (DrainOutcome::Clean, Some(out)),
        _ = async {
            // A dropped sender is not a signal: wait forever instead.
            if drain_started.await.is_ok() {
                tokio::time::sleep(grace).await;
            } else {
                std::future::pending::<()>().await;
            }
        } => (DrainOutcome::Forced, None),
        _ = async {
            if force.await.is_err() {
                std::future::pending::<()>().await;
            }
        } => (DrainOutcome::Forced, None),
    }
}

/// Port for CLI queries against a running gateway: explicit `--port`
/// wins, then the pidfile's recorded port (the gateway that is actually
/// running), then `PORT`, then the default. An invalid `PORT` is an
/// error, never a silent fallback to a port nobody is listening on.
fn resolve_cli_port(explicit: Option<u16>) -> anyhow::Result<u16> {
    resolve_cli_port_from(
        explicit,
        read_pid_record().and_then(|r| r.port),
        std::env::var("PORT").ok(),
    )
}

fn resolve_cli_port_from(
    explicit: Option<u16>,
    pidfile_port: Option<u16>,
    env_port: Option<String>,
) -> anyhow::Result<u16> {
    if let Some(port) = explicit.or(pidfile_port) {
        if port == 0 {
            anyhow::bail!("port 0 is not a usable gateway port; pass --port 1..=65535");
        }
        return Ok(port);
    }
    match env_port.filter(|v| !v.trim().is_empty()) {
        Some(raw) => raw
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or_else(|| anyhow!("invalid PORT {raw:?}: expected 1..=65535")),
        None => Ok(crate::config::DEFAULT_PORT),
    }
}

/// `status` — pidfile + health probe.
pub async fn status(base: Option<String>, port: Option<u16>) -> anyhow::Result<bool> {
    let has_base = base.is_some();
    let (resolved_base, port) = resolve_base_url(base, port)?;
    let pid = read_pid();
    let alive = pid.map(pid_alive).unwrap_or(false);
    let (healthy, gateway_build) = if has_base {
        probe_health_url(&format!("{resolved_base}/healthz"), false).await
    } else {
        probe_health(port).await
    };
    let base = has_base.then_some(resolved_base);
    if crate::is_json_output() {
        println!(
            "{}",
            serde_json::json!({
                "pid": pid,
                "alive": alive,
                "healthy": healthy,
                "port": port,
                "baseUrl": base,
                "gatewayBuild": gateway_build,
            })
        );
    } else {
        println!(
            "pid: {:?}  alive: {}  healthy({port}): {}  gatewayBuild: {}",
            pid,
            alive,
            healthy,
            gateway_build.as_deref().unwrap_or("unknown")
        );
    }
    Ok(healthy && (has_base || alive))
}

async fn probe_health(port: u16) -> (bool, Option<String>) {
    probe_health_url(&format!("http://127.0.0.1:{port}/healthz"), true).await
}

async fn probe_health_url(url: &str, check_instance: bool) -> (bool, Option<String>) {
    let client = crate::upstream::executor::explicit_egress_client();
    let url = url.to_string();
    let expected_instance = check_instance
        .then(|| read_pid_record().and_then(|r| r.instance))
        .flatten();
    match client.get(&url).timeout(Duration::from_secs(2)).send().await {
        Ok(r) => {
            if !r.status().is_success() {
                return (false, None);
            }
            let gateway_build = r
                .headers()
                .get("x-omniroute-build")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let service_ok = r
                .headers()
                .get("x-omniroute-service")
                .and_then(|v| v.to_str().ok())
                == Some("omniroute-rust");
            let instance_ok = match &expected_instance {
                Some(expected) => {
                    r.headers()
                        .get("x-omniroute-instance-id")
                        .and_then(|v| v.to_str().ok())
                        == Some(expected.as_str())
                }
                None => true,
            };
            (service_ok && instance_ok, gateway_build)
        }
        Err(_) => (false, None),
    }
}

/// `stop` — token-authenticated loopback stop first; signal only as a
/// strictly identity-verified Linux fallback.
pub async fn stop() -> anyhow::Result<()> {
    let Some(record) = read_pid_record() else {
        return Err(anyhow!("no pidfile at {}", pid_file().display()));
    };
    let pid = record.pid;
    if pid <= 1 {
        return Err(anyhow!(
            "refusing to signal pid {pid} from pidfile (invalid pid)"
        ));
    }
    if !pid_alive(pid) {
        // Already stopped (clean exit, crash, or a zombie the
        // parent never reaped): the desired end state holds, so
        // this is success with the stale pidfile cleaned, not a
        // failure. A reused pid is alive and does not take this
        // path; identity verification below still guards it.
        if read_pid() == Some(pid) {
            let _ = std::fs::remove_file(pid_file());
        }
        if crate::is_json_output() {
            println!(
                "{}",
                serde_json::json!({"stopped": true, "pid": pid, "already_stopped": true})
            );
        } else {
            println!("already stopped pid {pid} (stale pidfile removed)");
        }
        return Ok(());
    }
    let mut stopped_via_token = false;
    if let (Some(port), Some(token)) = (record.port, record.stop_token.as_deref()) {
        let client = crate::upstream::executor::explicit_egress_client();
        let url = format!("http://127.0.0.1:{port}/v1/admin/service/stop-token");
        if let Ok(resp) = client
            .post(&url)
            .header("x-omniroute-stop-token", token)
            // Our own pooled keepalive socket must not be the connection
            // the gateway's drain waits on while we wait for it to exit.
            .header(reqwest::header::CONNECTION, "close")
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            stopped_via_token = resp.status().is_success();
        }
        drop(client);
    }
    if !stopped_via_token {
        if let Err(e) = verify_pid_identity(&record) {
            return Err(anyhow!(e));
        }
        #[cfg(target_os = "linux")]
        {
            let out = std::process::Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status()
                .context("send SIGTERM")?;
            if !out.success() {
                return Err(anyhow!("failed to signal process {pid}"));
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            return Err(anyhow!(
                "stop token was not accepted and pid identity cannot be verified on this platform; refusing to signal pid {pid}"
            ));
        }
    }
    let deadline = std::time::Instant::now() + shutdown_grace() + Duration::from_secs(5);
    while pid_still_ours(&record) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if pid_still_ours(&record) {
        return Err(anyhow!(
            "process {pid} still running {}s after stop request ({}s drain grace + 5s flush budget); not stopped",
            shutdown_grace().as_secs() + 5,
            shutdown_grace().as_secs()
        ));
    }
    if read_pid() == Some(pid) {
        let _ = std::fs::remove_file(pid_file());
    }
    if crate::is_json_output() {
        println!("{}", serde_json::json!({"stopped": true, "pid": pid}));
    } else {
        println!("stopped pid {pid}");
    }
    Ok(())
}

fn normalize_base_url(base: &str) -> String {
    base.trim().trim_end_matches('/').to_string()
}

/// Resolve `--base-url` + `--port` together: an explicit port is
/// applied to the base URL (replacing any port it carries), never
/// silently ignored while the probe goes to the base URL's port
/// (Eli major). Without a base URL the port resolves as before
/// (explicit > pidfile > PORT > default). Returns the base URL to
/// dial and the port it actually names, for reporting.
fn resolve_base_url(base: Option<String>, port: Option<u16>) -> anyhow::Result<(String, u16)> {
    if port == Some(0) {
        anyhow::bail!("port 0 is not a usable gateway port; pass --port 1..=65535");
    }
    let Some(base) = base else {
        let port = resolve_cli_port(port)?;
        return Ok((format!("http://127.0.0.1:{port}"), port));
    };
    let normalized = normalize_base_url(&base);
    if normalized.is_empty() {
        anyhow::bail!(
            "--base-url is empty; pass a URL like http://127.0.0.1:20129 or drop the flag"
        );
    }
    match reqwest::Url::parse(&normalized) {
        Ok(mut url) => {
            if let Some(port) = port {
                url.set_port(Some(port)).map_err(|_| {
                    anyhow!("--port cannot be applied to --base-url {normalized:?}; put the port in the URL or drop --port")
                })?;
            }
            let effective_port = url
                .port_or_known_default()
                .unwrap_or(crate::config::DEFAULT_PORT);
            Ok((normalize_base_url(url.as_str()), effective_port))
        }
        Err(_) if port.is_some() => Err(anyhow!(
            "--base-url {normalized:?} is not a valid URL, so --port cannot be applied to it"
        )),
        // No port to apply: keep the legacy verbatim probe, which
        // reports unhealthy for a malformed base instead of erroring.
        Err(_) => Ok((normalized, crate::config::DEFAULT_PORT)),
    }
}

fn plaintext_http_host(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let hostport = authority.rsplit('@').next().unwrap_or_default();
    let host = match hostport.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => hostport.split(':').next().unwrap_or_default(),
    };
    Some(host.to_string())
}

fn warn_plaintext_key_target(url: &str, has_key: bool) {
    if !has_key {
        return;
    }
    let Some(host) = plaintext_http_host(url) else {
        return;
    };
    if !crate::is_loopback_bind_host(&host) {
        eprintln!(
            "warning: sending the API key over plaintext http to non-loopback host {host}; use https or a loopback base URL"
        );
    }
}

/// `models` — GET /v1/models from a running gateway.
pub async fn models(base: Option<String>, port: Option<u16>, api_key: Option<String>) -> anyhow::Result<()> {
    let (base, _port) = resolve_base_url(base, port)?;
    let url = format!("{base}/v1/models");
    warn_plaintext_key_target(
        &url,
        api_key.is_some() || std::env::var("OMNIROUTE_API_KEY").is_ok(),
    );
    let client = crate::upstream::executor::explicit_egress_client();
    let mut req = client.get(&url).timeout(Duration::from_secs(10));
    if let Some(k) = api_key
        .or_else(|| std::env::var("OMNIROUTE_API_KEY").ok())
        .filter(|k| crate::config::is_usable_api_key(k))
    {
        req = req.bearer_auth(k.trim());
    }
    let resp = req.send().await.context("GET /v1/models")?;
    let status = resp.status();
    let text = crate::upstream::executor::read_response_text_capped(
        resp,
        crate::upstream::executor::MAX_CATALOG_BODY_BYTES,
    )
    .await?;
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::json!({"raw": text}));
    if !status.is_success() {
        // One error channel: main prints the JSON error to stderr.
        return Err(anyhow!("HTTP {status}: {text}"));
    }
    if crate::is_json_output() {
        println!("{}", serde_json::to_string_pretty(&v)?);
    }
    if crate::is_json_output() {
        return Ok(());
    }
    println!("{:<44} {:<12}", "MODEL ID", "PROVIDER");
    if let Some(arr) = v.pointer("/data").and_then(|d| d.as_array()) {
        for m in arr {
            println!(
                "{:<44} {:<12}",
                m.get("id").and_then(|x| x.as_str()).unwrap_or("?"),
                m.get("provider").and_then(|x| x.as_str()).unwrap_or("?")
            );
        }
    }
    Ok(())
}

/// `providers` — GET /v1/providers from a running gateway.
pub async fn providers(base: Option<String>, port: Option<u16>, api_key: Option<String>) -> anyhow::Result<()> {
    let (base, _port) = resolve_base_url(base, port)?;
    let url = format!("{base}/v1/providers");
    warn_plaintext_key_target(
        &url,
        api_key.is_some() || std::env::var("OMNIROUTE_API_KEY").is_ok(),
    );
    let client = crate::upstream::executor::explicit_egress_client();
    let mut req = client.get(&url).timeout(Duration::from_secs(10));
    if let Some(k) = api_key
        .or_else(|| std::env::var("OMNIROUTE_API_KEY").ok())
        .filter(|k| crate::config::is_usable_api_key(k))
    {
        req = req.bearer_auth(k.trim());
    }
    let resp = req.send().await.context("GET /v1/providers")?;
    let status = resp.status();
    let text = crate::upstream::executor::read_response_text_capped(
        resp,
        crate::upstream::executor::MAX_CATALOG_BODY_BYTES,
    )
    .await?;
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::json!({}));
    if !status.is_success() {
        let hint = if status.as_u16() == 401 || status.as_u16() == 403 {
            " (providers needs management auth: set OMNIROUTE_API_KEY to the master key or use an admin key; a dashboard login session cannot be used from the CLI)"
        } else {
            ""
        };
        return Err(anyhow!("HTTP {status}: {text}{hint}"));
    }
    if crate::is_json_output() {
        println!("{}", serde_json::to_string_pretty(&v)?);
    }
    if crate::is_json_output() {
        return Ok(());
    }
    println!("{:<20} {:<10} {:<8} {:<10}", "PROVIDER", "FORMAT", "LOCAL", "KEY");
    if let Some(arr) = v.get("providers").and_then(|p| p.as_array()) {
        for p in arr {
            println!(
                "{:<20} {:<10} {:<8} {:<10}",
                p.get("id").and_then(|x| x.as_str()).unwrap_or("?"),
                p.get("format").and_then(|x| x.as_str()).unwrap_or("?"),
                p.get("isLocal").and_then(|x| x.as_bool()).unwrap_or(false),
                p.get("hasKey").and_then(|x| x.as_bool()).unwrap_or(false)
            );
        }
    }
    Ok(())
}

/// `combos` — configured combos (local config file, no server needed).
pub async fn combos() -> anyhow::Result<()> {
    let cfg = Config::load(None)?;
    if crate::is_json_output() {
        println!("{}", serde_json::to_string_pretty(&cfg.combos)?);
        return Ok(());
    }
    if cfg.combos.is_empty() {
        println!("no combos configured (define [[combos]] in omniroute.toml)");
        return Ok(());
    }
    for c in &cfg.combos {
        let strategy = c.strategy.clone().unwrap_or_else(|| "priority".into());
        let unknown = !crate::router::combo::is_known_strategy(&strategy);
        if unknown {
            eprintln!(
                "warning: combo {} has unknown strategy {strategy:?}; chat dispatch will refuse it until fixed",
                c.name
            );
        }
        println!(
            "{} ({}{}) → {}",
            c.name,
            strategy,
            if unknown { " UNKNOWN" } else { "" },
            c.providers.join(" → ")
        );
    }
    Ok(())
}

/// `mcp` — MCP server over stdio (newline-delimited JSON-RPC), sharing the
/// `/mcp` HTTP handler. Reads the local config/data dir at boot, so it is a
/// snapshot view: usage counters only cover what was persisted, not a
/// running gateway's live ring buffer. For live data point the client at
/// `POST /mcp` on the gateway instead. Stdout is the protocol channel —
/// diagnostics go to stderr only.
pub async fn mcp_stdio() -> anyhow::Result<()> {
    use std::io::{BufRead, Write};
    crate::set_read_only_mode(true);
    let config = Config::load(None).context("loading config")?;
    let state = crate::state::AppState::new(config);
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.context("reading stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<serde_json::Value>(&line) {
            Ok(payload) => crate::server::mcp::handle_payload(&state, &payload),
            Err(err) => Some(serde_json::json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": format!("parse error: {err}") },
            })),
        };
        if let Some(response) = response {
            writeln!(stdout, "{response}").context("writing stdout")?;
            stdout.flush().context("flushing stdout")?;
        }
    }
    Ok(())
}


/// Doctor's default-password verdict: (is_default, detail). The
/// effective password is what counts — an `OMNIROUTE_ADMIN_PASSWORD`
/// pin replaces the stored record on every boot, so a fresh dir with
/// a real env pin is NOT on CHANGEME (false-FAILing that correctly
/// secured LAN setup trains operators to ignore doctor), while a pin
/// set to CHANGEME itself still is. Without a pin, no auth record
/// means the first serve starts on CHANGEME.
fn doctor_default_password(
    auth_present: bool,
    auth_corrupt: bool,
    auth_default: bool,
    env_pin: Option<&str>,
    non_loopback: bool,
) -> (bool, String) {
    let (is_default, detail) = match env_pin {
        Some("CHANGEME") => (
            true,
            "OMNIROUTE_ADMIN_PASSWORD pins the dashboard password to CHANGEME".to_string(),
        ),
        Some(_) => (
            false,
            "pinned by OMNIROUTE_ADMIN_PASSWORD (not CHANGEME)".to_string(),
        ),
        None if auth_corrupt => (
            false,
            "dashboard-auth.json is corrupt; login is locked (503) until it is repaired or reset — CHANGEME does not apply".to_string(),
        ),
        None if !auth_present => (
            true,
            "no auth record yet (fresh install starts on CHANGEME, loopback-only)".to_string(),
        ),
        None if auth_default => (
            true,
            "still CHANGEME (loopback-only login; change it in Settings)".to_string(),
        ),
        None => (false, "changed".to_string()),
    };
    if is_default && non_loopback {
        (
            true,
            format!(
                "{detail} — on a non-loopback bind; set a real dashboard password before exposing it"
            ),
        )
    } else {
        (is_default, detail)
    }
}

/// `doctor` — validate config/data-dir/credentials. Read-only: creates
/// nothing, quarantines nothing, and a corrupt document is a FAIL, not
/// an OK with zero rows.
/// Which bind doctor judges, by layer: an explicit
/// `doctor --host` (the bind the operator is asking about), else
/// the running gateway's recorded bind host from its pidfile (the
/// bound socket's own record, so a `--host 0.0.0.0` serve is seen),
/// else config/env. Returns (host, port, source).
fn effective_doctor_bind(
    cli_host: Option<String>,
    running: Option<(String, u16)>,
    config_host: &str,
    config_port: u16,
) -> (String, u16, &'static str) {
    if let Some(host) = cli_host {
        let port = running.map(|(_, port)| port).unwrap_or(config_port);
        return (host, port, "doctor --host");
    }
    if let Some((host, port)) = running {
        return (host, port, "running gateway pidfile");
    }
    (config_host.to_string(), config_port, "config/env")
}

pub async fn doctor(cli_host: Option<String>) -> anyhow::Result<()> {
    let data_dir = resolve_data_dir();
    // (name, ok, warn, detail): warn = fresh-install/operator-attention
    // states that must not train operators to ignore FAIL, and do not
    // fail the exit code.
    let mut checks: Vec<(String, bool, bool, String)> = Vec::new();

    let dir_ok = data_dir.is_dir();
    #[cfg(unix)]
    let dir_mode = std::fs::metadata(&data_dir).ok().map(|meta| {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777
    });
    #[cfg(not(unix))]
    let dir_mode: Option<u32> = None;
    let dir_symlink = std::fs::symlink_metadata(&data_dir)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    let dir_exposed = dir_mode.is_some_and(|mode| mode & 0o077 != 0);
    // Exists-but-not-a-directory (a file, a dangling symlink, a FIFO)
    // is not a fresh install: serve cannot use it. A directory the
    // operator cannot write is likewise a FAIL, not OK.
    let dir_present = std::fs::symlink_metadata(&data_dir).is_ok();
    let dir_writable = !dir_ok
        || std::fs::metadata(&data_dir)
            .map(|meta| !meta.permissions().readonly())
            .unwrap_or(false);
    #[cfg(unix)]
    let dir_writable = dir_writable
        && dir_mode.is_none_or(|mode| mode & 0o200 != 0);
    let dir_broken = dir_present && !dir_ok;
    checks.push((
        "data dir".into(),
        !dir_exposed && !dir_broken && dir_writable,
        (!dir_ok && !dir_broken) || dir_symlink,
        if dir_broken {
            format!(
                "{} exists but is not a directory (file, dangling symlink or special file); serve cannot use it",
                data_dir.display()
            )
        } else if !dir_writable {
            format!(
                "{} is not writable by this user; serve cannot store state there",
                data_dir.display()
            )
        } else if !dir_ok {
            format!("{} does not exist (fresh install: serve creates it)", data_dir.display())
        } else if dir_symlink {
            format!("{} is a symlink; state and secrets live at its target", data_dir.display())
        } else if dir_exposed {
            format!(
                "{} mode {:o} is group/world-accessible; chmod 700 it (it holds credentials)",
                data_dir.display(),
                dir_mode.unwrap_or(0)
            )
        } else {
            data_dir.display().to_string()
        },
    ));

    let ts_shared = crate::config::is_ts_omniroute_data_dir(&data_dir);
    checks.push((
        "ts data dir sharing".into(),
        !ts_shared,
        false,
        if ts_shared {
            "data dir is the TypeScript OmniRoute dir — providers will be shared; point OMNIROUTE_DATA_DIR at ~/.omniroute-rust".into()
        } else {
            "not shared with TypeScript OmniRoute".into()
        },
    ));

    // Every tracked JSON document: parse + semantic spot checks.
    fn check_json<T: serde::de::DeserializeOwned>(
        checks: &mut Vec<(String, bool, bool, String)>,
        data_dir: &std::path::Path,
        name: &str,
        describe: impl Fn(&T) -> String,
    ) -> Option<T> {
        let path = data_dir.join(name);
        match crate::read_regular_file_to_string(&path) {
            Ok(text) => match serde_json::from_str::<T>(&text) {
                Ok(value) => {
                    checks.push((name.into(), true, false, describe(&value)));
                    Some(value)
                }
                Err(e) => {
                    checks.push((name.into(), false, false, format!("corrupt: {e}")));
                    None
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                checks.push((name.into(), true, false, "absent (fresh install)".into()));
                None
            }
            Err(e) => {
                checks.push((name.into(), false, false, format!("unreadable: {e}")));
                None
            }
        }
    }

    let connections = check_json::<Vec<crate::server::providers_admin::ProviderConnection>>(
        &mut checks,
        &data_dir,
        "provider-connections.json",
        |c| format!("{} connections", c.len()),
    );
    let api_keys = check_json::<Vec<crate::server::security::ApiKeyEntry>>(
        &mut checks,
        &data_dir,
        "api-keys.json",
        |k| format!("{} keys ({} enabled)", k.len(), k.iter().filter(|x| x.enabled).count()),
    );
    let auth = check_json::<crate::server::security::DashboardAuth>(
        &mut checks,
        &data_dir,
        "dashboard-auth.json",
        |_| "present".into(),
    );
    if let Some(auth) = &auth {
        if let Err(e) = auth.validate() {
            checks.push(("dashboard-auth semantics".into(), false, false, e));
        }
    }
    check_json::<Vec<crate::server::combos_admin::ManagedCombo>>(
        &mut checks, &data_dir, "combos.json", |c| format!("{} combos", c.len()),
    );
    check_json::<crate::server::settings::Settings>(
        &mut checks, &data_dir, "settings.json", |_| "present".into(),
    );
    check_json::<serde_json::Value>(
        &mut checks, &data_dir, "proxies.json", |_| "present".into(),
    );

    let creds = crate::config::load_credentials_file(&data_dir);
    checks.push((
        "provider-credentials.json".into(),
        creds.is_ok(),
        false,
        match &creds {
            Ok(m) => format!("{} providers", m.len()),
            Err(e) => e.to_string(),
        },
    ));

    // A credential stored under an unknown provider id (typo) or with an
    // empty key can never route; doctor must name it instead of
    // counting it as a configured provider.
    if let Ok(map) = &creds {
        let mut bad: Vec<String> = Vec::new();
        for (id, cred) in map {
            let known = crate::registry::static_registry()
                .iter()
                .any(|e| e.id == *id || e.aliases.iter().any(|a| a == id))
                || id.starts_with("openai-compatible")
                || id.starts_with("anthropic-compatible");
            if !known {
                bad.push(format!("{id} (unknown provider)"));
            } else if cred
                .api_key
                .as_deref()
                .is_some_and(|k| !crate::config::is_usable_api_key(k))
            {
                bad.push(format!("{id} (empty/unusable api key)"));
            }
        }
        bad.sort();
        if !bad.is_empty() {
            checks.push((
                "credential providers".into(),
                false,
                false,
                format!("stored credentials that can never route: {}", bad.join(", ")),
            ));
        }
    }

    let cfg = Config::load(None);
    checks.push((
        "config load".into(),
        cfg.is_ok(),
        false,
        match &cfg {
            Ok(c) => format!("port {}, {} providers with keys", c.port, c.providers_with_keys().len()),
            Err(e) => e.to_string(),
        },
    ));

    // Can it actually chat / is it exposed? Doctor must not say all-OK
    // for a gateway that cannot serve or is wide open.
    if let Ok(c) = &cfg {
        let has_connections = connections
            .as_ref()
            .is_some_and(|list| list.iter().any(|conn| conn.enabled));
        let has_env_keys = !c.providers_with_keys().is_empty();
        // Enabled-but-expired keys do not authenticate; counting
        // them made doctor claim inference auth was configured.
        let now = crate::server::security::now_ms();
        let keys_configured = api_keys
            .as_ref()
            .is_some_and(|k| k.iter().any(|key| key.is_active_at(now)));
        let no_key = c.api_key.is_none() && !keys_configured;
        checks.push((
            "can chat".into(),
            true,
            !(has_connections || has_env_keys) || no_key,
            if (has_connections || has_env_keys) && !no_key {
                "at least one enabled provider account/key and inference auth configured (provider key not validated)".into()
            } else if no_key {
                "inference auth is not configured, so chat is refused even with a provider account/key".into()
            } else {
                "no enabled provider connections and no provider keys configured".into()
            },
        ));
        // A set-but-unusable OMNIROUTE_API_KEY (too short/placeholder)
        // is treated as unset; doctor used to report only "none
        // configured", hiding why the operator's key did nothing.
        let env_key_unusable = c.api_key.is_none()
            && std::env::var("OMNIROUTE_API_KEY")
                .is_ok_and(|v| !v.trim().is_empty());
        checks.push((
            "inference auth".into(),
            true,
            no_key || env_key_unusable,
            inference_auth_detail(no_key, env_key_unusable),
        ));
        checks.push((
            "dashboard password env pin".into(),
            true,
            c.admin_password.is_some(),
            if c.admin_password.is_some() {
                "OMNIROUTE_ADMIN_PASSWORD is set and re-pins the dashboard password on every restart, overriding Settings changes and adding roughly two seconds of password-hash verification to each restart; removing it after first boot keeps the password".into()
            } else {
                "not pinned by OMNIROUTE_ADMIN_PASSWORD".into()
            },
        ));
        let unknown_strategies: Vec<String> = c
            .combos
            .iter()
            .filter_map(|combo| {
                let strategy = combo.strategy.as_deref().unwrap_or("priority");
                (!crate::router::combo::is_known_strategy(strategy))
                    .then(|| format!("{} ({strategy})", combo.name))
            })
            .collect();
        checks.push((
            "combo strategies".into(),
            unknown_strategies.is_empty(),
            false,
            if unknown_strategies.is_empty() {
                "all config combo strategies are known".into()
            } else {
                format!(
                    "unknown combo strategies (chat dispatch refuses them): {}",
                    unknown_strategies.join(", ")
                )
            },
        ));
        for p in c.providers_with_keys() {
            if let Some(entry) = c.effective_registry().get(&p) {
                checks.push((format!("provider {p}"), true, false, format!("{:?}", entry.format)));
            }
        }
    }
    // No auth record yet means the first serve starts on CHANGEME, so a
    // fresh install counts as default-password here. CHANGEME only logs
    // in from loopback, but a non-loopback bind with the default
    // password is exactly the configuration doctor exists to fail:
    // the dashboard is LAN-visible and one loopback-adjacent mistake
    // (proxy, tunnel, forwarded port) makes the known password live.
    // Judge the bind that is actually in effect, not only the one
    // config/env names: a gateway serving `--host 0.0.0.0` records
    // that host in its pidfile, and `doctor --host` asks about a
    // hypothetical bind directly. 127.0.0.2 is loopback here
    // exactly as it is at login (one definition).
    let running_bind = read_pid_record().and_then(|record| {
        // A stale pidfile naming a reused pid must not make doctor
        // judge some other process's bind.
        #[cfg(target_os = "linux")]
        let running = verify_pid_identity(&record).is_ok();
        #[cfg(not(target_os = "linux"))]
        let running = pid_alive(record.pid);
        if running {
            record
                .host
                .map(|host| (host, record.port.unwrap_or(crate::config::DEFAULT_PORT)))
        } else {
            None
        }
    });
    let effective_bind = cfg.as_ref().ok().map(|c| {
        effective_doctor_bind(cli_host.clone(), running_bind.clone(), &c.host, c.port)
    });
    let non_loopback = effective_bind
        .as_ref()
        .is_some_and(|(host, _, _)| !crate::is_loopback_bind_host(host));
    let auth_corrupt =
        auth.is_none() && data_dir.join("dashboard-auth.json").exists();
    let (default_password, default_detail) = doctor_default_password(
        auth.is_some(),
        auth_corrupt,
        auth.as_ref().is_some_and(|a| a.default_password),
        cfg.as_ref().ok().and_then(|c| c.admin_password.as_deref()),
        non_loopback,
    );
    checks.push((
        "default password".into(),
        !(default_password && non_loopback),
        default_password && !non_loopback,
        default_detail,
    ));


    // history.db: the largest state file was the one doctor never
    // looked at. Header magic + size + mode, read-only (no WAL open,
    // which would mutate/journal).
    {
        let db = data_dir.join(crate::history::DB_FILE);
        match std::fs::metadata(&db) {
            Ok(meta) if !meta.is_file() => {
                checks.push((
                    "history.db".into(),
                    false,
                    false,
                    "not a regular file".into(),
                ));
            }
            Ok(meta) => {
                // First 16 bytes only: history.db can be hundreds of MB.
                let header_ok = {
                    use std::io::Read;
                    let mut buf = [0u8; 16];
                    std::fs::File::open(&db)
                        .and_then(|mut f| f.read_exact(&mut buf))
                        .map(|_| &buf == b"SQLite format 3\0")
                        .unwrap_or(false)
                };
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o777
                };
                #[cfg(not(unix))]
                let mode = 0o600;
                checks.push((
                    "history.db".into(),
                    header_ok,
                    mode & 0o077 != 0,
                    format!(
                        "{} bytes, mode {mode:o}{}",
                        meta.len(),
                        if header_ok { "" } else { ", NOT a SQLite database" }
                    ),
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                checks.push((
                    "history.db".into(),
                    true,
                    false,
                    "absent (fresh install)".into(),
                ));
            }
            Err(e) => {
                checks.push(("history.db".into(), false, false, format!("unreadable: {e}")));
            }
        }
    }

    // Secret-bearing files must not be group/world-readable.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut exposed: Vec<String> = Vec::new();
        for name in [
            "dashboard-auth.json",
            "api-keys.json",
            "provider-connections.json",
            "provider-credentials.json",
            "proxies.json",
            "history.db",
        ] {
            if let Ok(meta) = std::fs::metadata(data_dir.join(name)) {
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    exposed.push(format!("{name} mode {mode:o}"));
                }
            }
        }
        checks.push((
            "secret file modes".into(),
            exposed.is_empty(),
            false,
            if exposed.is_empty() {
                "0600 or absent".into()
            } else {
                format!(
                    "group/world-readable secret files: {}; chmod 600 them",
                    exposed.join(", ")
                )
            },
        ));
    }

    // Log filter validity: serve falls back to info on a bad filter,
    // doctor should name it instead of the operator guessing.
    {
        let wanted = crate::config::configured_log_filter();
        let valid = tracing_subscriber::EnvFilter::try_new(&wanted).is_ok();
        checks.push((
            "log filter".into(),
            true,
            !valid,
            if valid {
                wanted
            } else {
                format!("invalid filter {wanted:?}; serve falls back to info")
            },
        ));
    }

    // Bind exposure vs auth state.
    if let Some((host, port, source)) = &effective_bind {
        let loopback = crate::is_loopback_bind_host(host);
        checks.push((
            "bind host".into(),
            true,
            !loopback,
            if loopback {
                format!("{host}:{port} (loopback, from {source})")
            } else {
                format!(
                    "{host}:{port} (non-loopback, from {source}: set a real dashboard password and OMNIROUTE_API_KEY)"
                )
            },
        ));
        if *source == "config/env" {
            checks.push((
                "bind host source".into(),
                true,
                true,
                "no running gateway bind record found; doctor judged config/env only and cannot see a `--host` bind of a gateway started elsewhere — pass `doctor --host <bind>` to check that bind".into(),
            ));
        }
    }

    if crate::is_json_output() {
        let arr: Vec<serde_json::Value> = checks
            .iter()
            .map(|(name, ok, warn, detail)| {
                serde_json::json!({
                    "check": name,
                    // ok must not contradict level: a WARN is not ok
                    // for a script reading only this field. The exit
                    // code still fails only on FAIL checks.
                    "ok": *ok && !*warn,
                    "level": if !ok { "fail" } else if *warn { "warn" } else { "ok" },
                    "detail": detail,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({"checks": arr}))?);
    } else {
        for (name, ok, warn, detail) in &checks {
            let level = if !ok {
                "FAIL"
            } else if *warn {
                "WARN"
            } else {
                "OK"
            };
            println!("{:<6} {:<28} {}", level, name, detail);
        }
    }
    if checks.iter().all(|(_, ok, _, _)| *ok) {
        Ok(())
    } else {
        Err(anyhow!("doctor found problems"))
    }
}

/// `omniroute reset-password [--password <pw> | --password-stdin]`
///
/// Parity with the upstream `bin/reset-password.mjs`:
/// * `--password <pw>` — explicit, non-interactive
/// * `--password-stdin` — the whole stdin stream is the password
/// * piped stdin without flags — first line is the password, an optional second
///   line is the confirmation and must match
/// * minimum length 8
///
/// The record lives in `$DATA_DIR/dashboard-auth.json` (salted SHA-256), so this
/// works with the gateway stopped.
pub fn reset_password(password: Option<String>, password_stdin: bool) -> anyhow::Result<()> {
    use std::io::Read;

    const MIN: usize = 8;
    let data_dir = resolve_data_dir();

    let new_password = match (password, password_stdin) {
        (Some(p), _) => p,
        (None, true) => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf).ok();
            buf.trim_end_matches(['\n', '\r']).to_string()
        }
        (None, false) => {
            if crate::stdin_is_tty() {
                // no TTY prompt in this build: require an explicit flag
                anyhow::bail!(
                    "no password provided — pass --password <pw> or --password-stdin (min {MIN} chars)"
                );
            }
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf).ok();
            let mut lines = buf.lines();
            let first = lines.next().unwrap_or("").trim_end_matches(['\n', '\r']).to_string();
            if let Some(second) = lines.next() {
                let second = second.trim_end_matches(['\n', '\r']);
                if !second.is_empty() && second != first {
                    anyhow::bail!("passwords do not match");
                }
            }
            first
        }
    };

    if new_password.chars().count() < MIN || new_password.chars().count() > 1024 {
        anyhow::bail!("password must be {MIN}..=1024 chars");
    }

    crate::server::security::reset_password(&data_dir, &new_password)
        .map_err(|e| anyhow::anyhow!("failed to write {}: {e}", data_dir.join("dashboard-auth.json").display()))?;

    if crate::is_json_output() {
        println!(
            "{}",
            serde_json::json!({"ok": true, "record": data_dir.join("dashboard-auth.json").display().to_string()})
        );
    } else {
        println!("admin password updated");
        println!("  record: {}", data_dir.join("dashboard-auth.json").display());
        println!("  restart the gateway for the new password to take effect if it is already running");
    }
    Ok(())
}

#[cfg(test)]
mod drain_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};


    #[test]
    fn proxy_env_warning_names_variables_never_values() {
        assert!(ignored_proxy_env_warning(&[]).is_none());
        let w = ignored_proxy_env_warning(&["HTTPS_PROXY", "http_proxy"]).unwrap();
        assert!(w.contains("HTTPS_PROXY, http_proxy"), "{w}");
        assert!(w.contains("ignored"), "{w}");
    }

    #[test]
    fn pid_record_parses_exe_with_spaces_and_token_fields() {
        let record = parse_pid_record(
            "4242 12345 /opt/my apps/omniroute\nport=20129 host=0.0.0.0 instance=abc stop_token=deadbeef\n",
        )
        .unwrap();
        assert_eq!(record.pid, 4242);
        assert_eq!(record.exe.as_deref(), Some("/opt/my apps/omniroute"));
        assert_eq!(record.port, Some(20129));
        assert_eq!(record.host.as_deref(), Some("0.0.0.0"));
        assert_eq!(record.instance.as_deref(), Some("abc"));
        assert_eq!(record.stop_token.as_deref(), Some("deadbeef"));
        assert!(cmdline_matches(
            &["/opt/my apps/omniroute".to_string(), "serve".to_string()],
            record.exe.as_deref()
        ));
        assert!(!cmdline_matches(
            &["/bin/sleep".to_string(), "omniroute".to_string()],
            record.exe.as_deref()
        ));
    }

    #[test]
    fn startup_warnings_cover_missing_key_default_password_and_env_pin() {
        let w = startup_security_warnings("0.0.0.0", false, false, true, false);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].contains("no API key configured"), "{}", w[0]);
        assert!(w[1].contains("CHANGEME"), "{}", w[1]);
        let w = startup_security_warnings("127.0.0.1", false, false, true, false);
        assert_eq!(w.len(), 1, "loopback missing key still warns: {w:?}");
        let w = startup_security_warnings("127.0.0.1", true, false, false, true);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("OMNIROUTE_ADMIN_PASSWORD"), "{}", w[0]);
        assert!(startup_security_warnings("0.0.0.0", true, false, false, false).is_empty());
        assert!(startup_security_warnings("0.0.0.0", false, true, false, false).is_empty());
    }


    #[test]
    fn doctor_bind_layers_cli_then_running_then_config() {
        // CLI --host wins; running pidfile bind beats config (a
        // `--host 0.0.0.0` serve is seen); config is the fallback.
        assert_eq!(
            effective_doctor_bind(Some("127.0.0.2".into()), Some(("0.0.0.0".into(), 20129)), "127.0.0.1", 20129),
            ("127.0.0.2".to_string(), 20129, "doctor --host")
        );
        assert_eq!(
            effective_doctor_bind(None, Some(("0.0.0.0".into(), 20130)), "127.0.0.1", 20129),
            ("0.0.0.0".to_string(), 20130, "running gateway pidfile")
        );
        assert_eq!(
            effective_doctor_bind(None, None, "127.0.0.1", 20129),
            ("127.0.0.1".to_string(), 20129, "config/env")
        );
        // One loopback definition at the bind layer.
        for host in ["127.0.0.1", "127.0.0.2", "127.5.0.9", "::1", "[::1]", "::ffff:127.0.0.1", "localhost", "LOCALHOST", "localhost."] {
            assert!(crate::is_loopback_bind_host(host), "{host}");
            let w = startup_security_warnings(host, true, false, true, false);
            assert!(w.is_empty(), "{host} loopback CHANGEME must not warn: {w:?}");
        }
        for host in ["0.0.0.0", "::", "192.168.1.5", "example.com", "sub.localhost"] {
            assert!(!crate::is_loopback_bind_host(host), "{host}");
        }
    }

    #[tokio::test]
    async fn localhost_binds_both_loopback_families() {
        let listeners = bind_listeners("localhost", 0).await.unwrap();
        let addrs: Vec<std::net::SocketAddr> =
            listeners.iter().map(|l| l.local_addr().unwrap()).collect();
        // Port 0 gives each family its own ephemeral port; the
        // contract is both families present when available.
        assert!(addrs.iter().any(|a| a.ip().is_ipv4()), "{addrs:?}");
        if std::net::TcpListener::bind("[::1]:0").is_ok() {
            assert!(addrs.iter().any(|a| a.ip().is_ipv6()), "{addrs:?}");
        }
        assert!(addrs.iter().all(|a| crate::is_loopback_ip(a.ip())), "{addrs:?}");
        // Explicit single-family binds stay single.
        let listeners = bind_listeners("127.0.0.1", 0).await.unwrap();
        assert_eq!(listeners.len(), 1);
    }

    #[test]
    fn doctor_default_password_consults_env_pin_first() {
        // Correctly secured LAN setup: fresh dir, real env pin,
        // non-loopback — not default, no false FAIL.
        let (is_default, detail) =
            doctor_default_password(false, false, false, Some("a-real-password"), true);
        assert!(!is_default);
        assert!(detail.contains("OMNIROUTE_ADMIN_PASSWORD"), "{detail}");
        // Pinning CHANGEME itself is still the default, and fails the
        // non-loopback wording.
        let (is_default, detail) =
            doctor_default_password(false, false, false, Some("CHANGEME"), true);
        assert!(is_default);
        assert!(detail.contains("non-loopback"), "{detail}");
        // No pin: fresh install and stored default are default;
        // a changed password is not.
        assert!(doctor_default_password(false, false, false, None, false).0);
        assert!(doctor_default_password(true, false, true, None, false).0);
        assert!(!doctor_default_password(true, false, false, None, true).0);
        let (is_default, detail) = doctor_default_password(false, true, false, None, false);
        assert!(!is_default);
        assert!(detail.contains("locked"), "{detail}");
        // A real pin overrides even a stored CHANGEME record, because
        // it re-pins on every boot.
        assert!(!doctor_default_password(true, false, true, Some("a-real-password"), true).0);
    }

    #[test]
    fn cli_port_resolution_order() {
        assert_eq!(resolve_cli_port_from(Some(1), Some(2), Some("3".into())).unwrap(), 1);
        assert_eq!(resolve_cli_port_from(None, Some(2), Some("3".into())).unwrap(), 2);
        assert_eq!(resolve_cli_port_from(None, None, Some(" 3 ".into())).unwrap(), 3);
        assert_eq!(
            resolve_cli_port_from(None, None, None).unwrap(),
            crate::config::DEFAULT_PORT
        );
        assert!(resolve_cli_port_from(None, None, Some("99999".into())).is_err());
        assert!(resolve_cli_port_from(None, None, Some("0".into())).is_err());
    }

    #[test]
    fn allocator_collect_gate() {
        assert!(!should_collect_allocator(Some(30 * 1024)));
        assert!(!should_collect_allocator(Some(ALLOCATOR_COLLECT_RSS_KIB)));
        assert!(should_collect_allocator(Some(ALLOCATOR_COLLECT_RSS_KIB + 1)));
        assert!(should_collect_allocator(None));
    }

    #[test]
    fn shutdown_grace_parsing() {
        assert_eq!(parse_shutdown_grace(None), Duration::from_secs(10));
        assert_eq!(parse_shutdown_grace(Some("3")), Duration::from_secs(3));
        assert_eq!(parse_shutdown_grace(Some(" 0 ")), Duration::from_secs(0));
        assert_eq!(parse_shutdown_grace(Some("9999")), Duration::from_secs(60));
        assert_eq!(parse_shutdown_grace(Some("soon")), Duration::from_secs(10));
        assert_eq!(parse_shutdown_grace(Some("")), Duration::from_secs(10));
    }

    #[test]
    fn cli_port_zero_is_refused_not_probed() {
        assert!(resolve_cli_port_from(Some(0), None, None).is_err());
        assert!(resolve_cli_port_from(None, Some(0), None).is_err());
        assert_eq!(resolve_cli_port_from(Some(20129), None, None).unwrap(), 20129);
    }

    /// Real axum server with /slow (300ms) and /hang (30s) handlers,
    /// wired exactly like `serve`: graceful shutdown on one channel,
    /// drain deadline + force via `run_server_with_drain`.
    async fn spawn_drain_server(
        grace: Duration,
    ) -> (
        std::net::SocketAddr,
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<DrainOutcome>,
    ) {
        let app = axum::Router::new()
            .route("/slow", axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                "done"
            }))
            .route("/hang", axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                "never"
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (graceful_tx, graceful_rx) = tokio::sync::oneshot::channel::<()>();
        let (drain_tx, drain_rx) = tokio::sync::oneshot::channel::<()>();
        let (force_tx, force_rx) = tokio::sync::oneshot::channel::<()>();
        let server = axum::serve(listener, app).with_graceful_shutdown(async move {
            let _ = graceful_rx.await;
        });
        let task = tokio::spawn(async move {
            let (outcome, _) = run_server_with_drain(server, drain_rx, force_rx, grace).await;
            outcome
        });
        // One sender drives both graceful shutdown and the drain clock,
        // mirroring the signal task in `serve`.
        let (signal_tx, signal_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            if signal_rx.await.is_ok() {
                let _ = graceful_tx.send(());
                let _ = drain_tx.send(());
            }
            std::future::pending::<()>().await;
        });
        (addr, signal_tx, force_tx, task)
    }

    async fn raw_get(addr: std::net::SocketAddr, path: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(format!("GET {path} HTTP/1.0\r\nHost: {addr}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut buf = String::new();
        let _ = stream.read_to_string(&mut buf).await;
        buf
    }

    #[tokio::test]
    async fn sigterm_drain_lets_inflight_request_finish() {
        let (addr, signal, _force, server) =
            spawn_drain_server(Duration::from_secs(5)).await;
        let request = tokio::spawn(raw_get(addr, "/slow"));
        tokio::time::sleep(Duration::from_millis(50)).await; // in-flight
        let _ = signal.send(());
        let response = tokio::time::timeout(Duration::from_secs(5), request)
            .await
            .expect("in-flight request must not be cut by SIGTERM drain")
            .unwrap();
        assert!(response.contains("200"), "{response}");
        assert!(response.contains("done"), "{response}");
        let outcome = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server exits after drain")
            .unwrap();
        assert_eq!(outcome, DrainOutcome::Clean);
    }

    #[tokio::test]
    async fn sigterm_drain_forces_exit_after_grace_despite_hanging_stream() {
        let (addr, signal, _force, server) =
            spawn_drain_server(Duration::from_millis(150)).await;
        let _request = tokio::spawn(raw_get(addr, "/hang"));
        tokio::time::sleep(Duration::from_millis(50)).await; // in-flight, hanging
        let started = std::time::Instant::now();
        let _ = signal.send(());
        let outcome = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("drain must not hang on a long-lived stream")
            .unwrap();
        assert_eq!(outcome, DrainOutcome::Forced);
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn second_signal_forces_immediate_exit() {
        let (addr, signal, force, server) =
            spawn_drain_server(Duration::from_secs(60)).await;
        let _request = tokio::spawn(raw_get(addr, "/hang"));
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = signal.send(());
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = std::time::Instant::now();
        let _ = force.send(());
        let outcome = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("second signal must force exit")
            .unwrap();
        assert_eq!(outcome, DrainOutcome::Forced);
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn graceful_shutdown_closes_idle_keepalive_connections() {
        // Regression: `omniroute stop` reported failure after 15s on an
        // idle gateway because the drain waited on idle keepalive
        // sockets (including the stop client's own) until the grace
        // timer force-closed them.
        let app = axum::Router::new().route("/ok", axum::routing::get(|| async { "ok" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (graceful_tx, graceful_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve_with_limits(vec![listener], app, graceful_rx));
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(format!("GET /ok HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while !String::from_utf8_lossy(&buf).contains("ok") {
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                .await
                .expect("response arrives")
                .unwrap();
            assert!(n > 0, "connection closed before response");
            buf.extend_from_slice(&chunk[..n]);
        }
        // Socket stays open and idle (keepalive) across the shutdown.
        let started = std::time::Instant::now();
        let _ = graceful_tx.send(());
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("idle keepalive must not hold the drain open")
            .unwrap()
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        drop(stream);
    }
}

/// True when `--api-key` was actually on argv (vs clap filling it
/// from `OMNIROUTE_API_KEY`): only the argv form is visible in `ps`.
pub fn argv_has_api_key(args: impl IntoIterator<Item = String>) -> bool {
    args.into_iter()
        .any(|arg| arg == "--api-key" || arg.starts_with("--api-key="))
}

fn inference_auth_detail(no_key: bool, env_key_unusable: bool) -> String {
    if env_key_unusable && no_key {
        "OMNIROUTE_API_KEY is set but too short or a placeholder (<16 random chars), so it is treated as unset: inference is refused until a dashboard API key is created or a real OMNIROUTE_API_KEY is set".into()
    } else if env_key_unusable {
        // Dashboard keys are configured, so inference is not refused;
        // only the env master key itself does nothing.
        "OMNIROUTE_API_KEY is set but too short or a placeholder (<16 random chars), so it is treated as unset; inference requires a dashboard API key or a real OMNIROUTE_API_KEY".into()
    } else if no_key {
        "api key required, but none configured: inference is refused until a dashboard API key is created or OMNIROUTE_API_KEY is set".into()
    } else {
        "api key required".into()
    }
}

#[cfg(test)]
mod r30f_tests {
    use super::{argv_has_api_key, inference_auth_detail};

    #[test]
    fn env_filled_api_key_is_not_argv() {
        assert!(!argv_has_api_key(["serve".to_string()]));
        assert!(argv_has_api_key([
            "serve".to_string(),
            "--api-key".to_string(),
            "x".to_string()
        ]));
        assert!(argv_has_api_key(["--api-key=x".to_string()]));
        assert!(!argv_has_api_key(["--api-key-file=x".to_string()]));
    }

    #[test]
    fn proc_state_parses_past_comm_with_parens() {
        assert_eq!(super::proc_state_from_stat("123 (omniroute) S 1 2 3"), Some('S'));
        assert_eq!(
            super::proc_state_from_stat("123 (weird ) name) Z 1 2 3"),
            Some('Z'),
            "zombie state must survive a comm containing parens/spaces"
        );
        assert_eq!(super::proc_state_from_stat("garbage"), None);
    }

    #[test]
    fn base_url_trailing_slashes_are_normalized() {
        assert_eq!(
            super::normalize_base_url("http://127.0.0.1:20129///"),
            "http://127.0.0.1:20129"
        );
        assert_eq!(
            super::resolve_base_url(Some("https://gw.example/".into()), None).unwrap(),
            ("https://gw.example".to_string(), 443)
        );
    }

    #[test]
    fn explicit_port_is_applied_to_base_url_not_ignored() {
        // --base-url + --port: the port wins over any port (or the
        // scheme default) in the URL, path prefix preserved.
        assert_eq!(
            super::resolve_base_url(Some("http://gw.example".into()), Some(20130)).unwrap(),
            ("http://gw.example:20130".to_string(), 20130)
        );
        assert_eq!(
            super::resolve_base_url(Some("http://gw.example:9999/prefix/".into()), Some(20130))
                .unwrap(),
            ("http://gw.example:20130/prefix".to_string(), 20130)
        );
        assert_eq!(
            super::resolve_base_url(Some("http://gw.example:9999".into()), None).unwrap(),
            ("http://gw.example:9999".to_string(), 9999)
        );
        assert!(super::resolve_base_url(Some("http://gw.example".into()), Some(0)).is_err());
        assert!(super::resolve_base_url(Some("not a url".into()), Some(20130)).is_err());
        // Empty base URL is an explicit error, never a probe of a
        // relative path against nothing.
        for empty in ["", "   ", "///"] {
            assert!(
                super::resolve_base_url(Some(empty.into()), None).is_err(),
                "{empty:?}"
            );
            assert!(
                super::resolve_base_url(Some(empty.into()), Some(20130)).is_err(),
                "{empty:?}"
            );
        }
    }

    #[test]
    fn plaintext_http_host_parses_scheme_case_ipv6_and_userinfo() {
        assert_eq!(
            super::plaintext_http_host("HTTP://gw.example:20129/v1/models").as_deref(),
            Some("gw.example")
        );
        assert_eq!(
            super::plaintext_http_host("http://[::1]:20129/v1/models").as_deref(),
            Some("::1")
        );
        assert_eq!(
            super::plaintext_http_host("http://user@localhost/v1/models").as_deref(),
            Some("localhost")
        );
        assert_eq!(
            super::plaintext_http_host("http://localhost@gw.example/v1/models").as_deref(),
            Some("gw.example")
        );
        assert_eq!(
            super::plaintext_http_host("https://gw.example/v1/models"),
            None
        );
    }

    #[test]
    fn doctor_names_too_short_env_key() {
        assert!(inference_auth_detail(true, true).contains("too short"));
        // Dashboard keys configured: name the dead env key without
        // claiming inference is refused.
        let with_dashboard_keys = inference_auth_detail(false, true);
        assert!(
            with_dashboard_keys.contains("too short"),
            "{with_dashboard_keys}"
        );
        assert!(
            !with_dashboard_keys.contains("refused"),
            "{with_dashboard_keys}"
        );
        assert!(inference_auth_detail(true, false).contains("none configured"));
        assert_eq!(inference_auth_detail(false, false), "api key required");
    }
}
