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
        instance: None,
        stop_token: None,
    };
    for line in lines {
        for field in line.split_whitespace() {
            if let Some((key, value)) = field.split_once('=') {
                match key {
                    "port" => record.port = value.parse().ok(),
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
    parse_pid_record(&std::fs::read_to_string(pid_file()).ok()?)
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

fn write_pid_file(port: u16, stop_token: &str) {
    let pid = std::process::id();
    let start = proc_start_ticks(pid as i32).unwrap_or(0);
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let instance = crate::server::health::instance_id();
    let _ = crate::write_secret_file(
        &pid_file(),
        &format!("{pid} {start} {exe}\nport={port} instance={instance} stop_token={stop_token}\n"),
    );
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
    }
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

#[cfg(not(windows))]
fn pid_alive(pid: i32) -> bool {
    if pid <= 1 {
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

/// Startup security warnings: open inference and the default password
/// are survivable on loopback, dangerous on a shared bind — either way
/// the operator hears about it at boot, not after an incident.
pub fn startup_security_warnings(
    host: &str,
    has_master_key: bool,
    has_enabled_api_keys: bool,
    using_default_password: bool,
) -> Vec<String> {
    let loopback_bind = host
        .parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(host.eq_ignore_ascii_case("localhost"));
    let mut warnings = Vec::new();
    if !has_master_key && !has_enabled_api_keys {
        warnings.push(if loopback_bind {
            "inference is OPEN (no OMNIROUTE_API_KEY and no dashboard API keys): anyone who can reach this port can spend provider quota".to_string()
        } else {
            format!("inference is OPEN on non-loopback bind {host} (no OMNIROUTE_API_KEY and no dashboard API keys): anyone who can reach this port can spend provider quota — set OMNIROUTE_API_KEY or create an API key")
        });
    }
    if using_default_password && !loopback_bind {
        warnings.push(format!(
            "dashboard still uses the default CHANGEME password on non-loopback bind {host}: remote default-password login is refused, but change it (Settings, OMNIROUTE_ADMIN_PASSWORD, or `omniroute reset-password`)"
        ));
    }
    warnings
}

/// `serve` — start the gateway in the foreground (records a pidfile).
pub async fn serve(
    port: Option<u16>,
    host: Option<String>,
    api_key: Option<String>,
) -> anyhow::Result<()> {
    let mut config = Config::load(port).context("loading config")?;
    if let Some(h) = host {
        config.host = h;
    }
    if let Some(key) = api_key.filter(|k| crate::config::is_usable_api_key(k)) {
        // `serve --api-key` must actually close inference (it was parsed
        // globally and ignored, leaving inference open). argv is visible
        // in `ps`; OMNIROUTE_API_KEY is the preferred channel.
        eprintln!("[SECURITY] WARNING: --api-key on the command line is visible in process listings; prefer OMNIROUTE_API_KEY");
        config.api_key = Some(key);
    }
    // Data-dir lock + bind BEFORE any state side effects (auth rewrite,
    // history restore, background jobs): a second instance or a port
    // conflict must fail without touching the running gateway's state.
    let _data_dir_lock = acquire_data_dir_lock(&config.data_dir)?;
    let addr = format!("{}:{}", config.host, config.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .context(format!("bind {addr}"))?;
    let stop_token = crate::server::security::random_id(64);
    crate::service_control::set_stop_token(Some(stop_token.clone()));
    write_pid_file(config.port, &stop_token);
    // Validate before background tasks or binding a port. API-key-only users
    // do not need subscription OAuth clients; enabled subscription accounts do.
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
    for connection in connections.all_unmasked().into_iter().filter(|c| c.enabled) {
        clients.validate_connection(&connection)
            .map_err(|e| anyhow::anyhow!("{}", e.message))?;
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
    // OpenCode Zen free lane: warm the roster from the on-disk snapshot (so a
    // cold boot answers immediately) and keep the live directory fresh.
    let free_cached = crate::opencode_free::bootstrap(&config.data_dir);
    if config.opencode_free_auto_update {
        tracing::info!(
            "opencode free lane: {} cached ids; refreshing from {}",
            free_cached,
            crate::redact_url_for_log(&config.opencode_free_url)
        );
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
    for warning in startup_security_warnings(
        &state.config.host,
        state.config.api_key.as_deref().is_some_and(crate::config::is_usable_api_key),
        state.api_keys.ever_configured(),
        state.auth.is_default_password(),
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
            }
        });
    }
    let app = crate::server::build_router(state.clone());
    tracing::info!("omniroute-rust v{} listening on http://{}", crate::VERSION_LONG, addr);
    sd_notify_ready();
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
    // SIGHUP must not kill the gateway leaving a stale pidfile: log and
    // keep serving (there is no config-reload semantics to honour).
    #[cfg(unix)]
    tokio::spawn(async {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut hup) = signal(SignalKind::hangup()) {
            while hup.recv().await.is_some() {
                tracing::info!("SIGHUP received; ignoring (no reload semantics)");
            }
        }
    });
    let coordinator_action = requested_action.clone();
    let mut control_rx = crate::service_control::register();
    tokio::spawn(async move {
        let first = tokio::select! {
            _ = shutdown_signal() => None,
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
            _ = shutdown_signal() => {},
            _ = control_rx.recv() => {},
        }
        tracing::warn!("second shutdown signal/action; forcing exit now");
        let _ = force_tx.send(());
        // Hold the senders so a dropped channel can never look like a signal.
        std::future::pending::<()>().await;
    });
    let server = serve_with_limits(listener, app, graceful_rx);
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
fn sd_notify_ready() {
    #[cfg(unix)]
    {
        let Some(socket) = std::env::var_os("NOTIFY_SOCKET") else {
            return;
        };
        let path = socket.to_string_lossy().into_owned();
        // Abstract-namespace sockets are spelled `@name` in the env.
        let addr = if let Some(name) = path.strip_prefix('@') {
            format!("\0{name}")
        } else {
            path
        };
        match std::os::unix::net::UnixDatagram::unbound()
            .and_then(|sock| sock.send_to(b"READY=1", addr))
        {
            Ok(_) => tracing::debug!("sd_notify READY=1 sent"),
            Err(e) => tracing::warn!(error = %e, "sd_notify failed"),
        }
    }
}

async fn serve_with_limits(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    mut graceful: tokio::sync::oneshot::Receiver<()>,
) -> std::io::Result<()> {
    use tower::ServiceExt as _;
    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_INBOUND_CONNECTIONS));
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut graceful => break,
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
                    let mut builder = hyper_util::server::conn::auto::Builder::new(
                        hyper_util::rt::TokioExecutor::new(),
                    );
                    builder
                        .http1()
                        .timer(hyper_util::rt::TokioTimer::new())
                        .header_read_timeout(HEADER_READ_TIMEOUT)
                        .max_buf_size(256 * 1024);
                    let io = hyper_util::rt::TokioIo::new(stream);
                    if let Err(error) = builder.serve_connection(io, service).await {
                        tracing::debug!(%error, %remote, "connection closed with error");
                    }
                });
            }
        }
        // Reap finished connections so the JoinSet itself stays bounded.
        while connections.try_join_next().is_some() {}
    }
    while connections.join_next().await.is_some() {}
    Ok(())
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

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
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
    let secs = raw
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SECS)
        .min(60);
    Duration::from_secs(secs)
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

/// `status` — pidfile + health probe.
pub async fn status(port: u16) -> anyhow::Result<bool> {
    let pid = read_pid();
    let alive = pid.map(pid_alive).unwrap_or(false);
    let healthy = probe_health(port).await;
    if crate::is_json_output() {
        println!(
            "{}",
            serde_json::json!({
                "pid": pid,
                "alive": alive,
                "healthy": healthy,
                "port": port,
            })
        );
    } else {
        println!(
            "pid: {:?}  alive: {}  healthy({port}): {}",
            pid,
            alive,
            healthy
        );
    }
    Ok(alive && healthy)
}

async fn probe_health(port: u16) -> bool {
    let client = crate::upstream::executor::explicit_egress_client();
    let url = format!("http://127.0.0.1:{port}/healthz");
    let expected_instance = read_pid_record().and_then(|r| r.instance);
    match client.get(&url).timeout(Duration::from_secs(2)).send().await {
        Ok(r) => {
            if !r.status().is_success() {
                return false;
            }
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
            service_ok && instance_ok
        }
        Err(_) => false,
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
        return Err(anyhow!("process {pid} not running"));
    }
    let mut stopped_via_token = false;
    if let (Some(port), Some(token)) = (record.port, record.stop_token.as_deref()) {
        let client = crate::upstream::executor::explicit_egress_client();
        let url = format!("http://127.0.0.1:{port}/v1/admin/service/stop-token");
        if let Ok(resp) = client
            .post(&url)
            .header("x-omniroute-stop-token", token)
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            stopped_via_token = resp.status().is_success();
        }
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
    while pid_alive(pid) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if pid_alive(pid) {
        return Err(anyhow!(
            "process {pid} still running after stop request + {}s grace; not stopped",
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

fn base_url(base: Option<String>, port: u16) -> String {
    base.unwrap_or_else(|| format!("http://127.0.0.1:{port}"))
}

/// `models` — GET /v1/models from a running gateway.
pub async fn models(base: Option<String>, port: u16, api_key: Option<String>) -> anyhow::Result<()> {
    let url = format!("{}/v1/models", base_url(base, port));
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
    if crate::is_json_output() {
        println!("{}", serde_json::to_string_pretty(&v)?);
    }
    if !status.is_success() {
        return Err(anyhow!("HTTP {status}: {text}"));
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
pub async fn providers(base: Option<String>, port: u16, api_key: Option<String>) -> anyhow::Result<()> {
    let url = format!("{}/v1/providers", base_url(base, port));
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
    if crate::is_json_output() {
        println!("{}", serde_json::to_string_pretty(&v)?);
    }
    if !status.is_success() {
        return Err(anyhow!("HTTP {status}: {text}"));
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
        println!("no combos configured (define [combos] in omniroute.toml)");
        return Ok(());
    }
    for c in &cfg.combos {
        println!(
            "{} ({}) → {}",
            c.name,
            c.strategy.clone().unwrap_or_else(|| "priority".into()),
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

/// `doctor` — validate config/data-dir/credentials. Read-only: creates
/// nothing, quarantines nothing, and a corrupt document is a FAIL, not
/// an OK with zero rows.
pub async fn doctor() -> anyhow::Result<()> {
    let data_dir = resolve_data_dir();
    // (name, ok, warn, detail): warn = fresh-install/operator-attention
    // states that must not train operators to ignore FAIL, and do not
    // fail the exit code.
    let mut checks: Vec<(String, bool, bool, String)> = Vec::new();

    let dir_ok = data_dir.is_dir();
    checks.push((
        "data dir".into(),
        true,
        !dir_ok,
        if dir_ok {
            data_dir.display().to_string()
        } else {
            format!("{} does not exist (fresh install: serve creates it)", data_dir.display())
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
        match std::fs::read_to_string(&path) {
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
        checks.push((
            "can chat".into(),
            true,
            !(has_connections || has_env_keys),
            if has_connections || has_env_keys {
                "at least one enabled provider account/key".into()
            } else {
                "no enabled provider connections and no provider keys configured".into()
            },
        ));
        let keys_configured = api_keys.as_ref().is_some_and(|k| !k.is_empty())
            || data_dir.join("api-keys.json").exists();
        let open_inference = c.api_key.is_none() && !keys_configured;
        checks.push((
            "inference auth".into(),
            !open_inference,
            false,
            if open_inference {
                "OPEN: no OMNIROUTE_API_KEY and no dashboard API keys ever created".into()
            } else {
                "api key required".into()
            },
        ));
        for p in c.providers_with_keys() {
            if let Some(entry) = c.effective_registry().get(&p) {
                checks.push((format!("provider {p}"), true, false, format!("{:?}", entry.format)));
            }
        }
    }
    let default_password = auth.as_ref().is_some_and(|a| a.default_password);
    checks.push((
        "default password".into(),
        true,
        default_password,
        if default_password {
            "still CHANGEME (loopback-only login; change it in Settings)".into()
        } else if auth.is_none() {
            "no auth record yet (fresh install starts on CHANGEME, loopback-only)".into()
        } else {
            "changed".into()
        },
    ));


    // history.db: the largest state file was the one doctor never
    // looked at. Header magic + size + mode, read-only (no WAL open,
    // which would mutate/journal).
    {
        let db = data_dir.join(crate::history::DB_FILE);
        match std::fs::metadata(&db) {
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
            true,
            !exposed.is_empty(),
            if exposed.is_empty() {
                "0600 or absent".into()
            } else {
                format!("group/world-readable: {}", exposed.join(", "))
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
    if let Ok(c) = &cfg {
        let loopback = matches!(c.host.as_str(), "127.0.0.1" | "::1" | "localhost");
        checks.push((
            "bind host".into(),
            true,
            !loopback,
            if loopback {
                format!("{}:{} (loopback)", c.host, c.port)
            } else {
                format!(
                    "{}:{} (non-loopback: set a real dashboard password and OMNIROUTE_API_KEY)",
                    c.host, c.port
                )
            },
        ));
    }

    if crate::is_json_output() {
        let arr: Vec<serde_json::Value> = checks
            .iter()
            .map(|(name, ok, warn, detail)| {
                serde_json::json!({
                    "check": name,
                    "ok": ok,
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
    fn pid_record_parses_exe_with_spaces_and_token_fields() {
        let record = parse_pid_record(
            "4242 12345 /opt/my apps/omniroute\nport=20129 instance=abc stop_token=deadbeef\n",
        )
        .unwrap();
        assert_eq!(record.pid, 4242);
        assert_eq!(record.exe.as_deref(), Some("/opt/my apps/omniroute"));
        assert_eq!(record.port, Some(20129));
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
    fn startup_warnings_cover_open_inference_and_default_password() {
        let w = startup_security_warnings("0.0.0.0", false, false, true);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].contains("OPEN on non-loopback"), "{}", w[0]);
        assert!(w[1].contains("CHANGEME"), "{}", w[1]);
        let w = startup_security_warnings("127.0.0.1", false, false, true);
        assert_eq!(w.len(), 1, "loopback open inference still warns: {w:?}");
        assert!(startup_security_warnings("0.0.0.0", true, false, false).is_empty());
        assert!(startup_security_warnings("0.0.0.0", false, true, false).is_empty());
    }

    #[test]
    fn shutdown_grace_parsing() {
        assert_eq!(parse_shutdown_grace(None), Duration::from_secs(10));
        assert_eq!(parse_shutdown_grace(Some("3")), Duration::from_secs(3));
        assert_eq!(parse_shutdown_grace(Some(" 0 ")), Duration::from_secs(0));
        assert_eq!(parse_shutdown_grace(Some("9999")), Duration::from_secs(60));
        assert_eq!(parse_shutdown_grace(Some("soon")), Duration::from_secs(10));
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
}
