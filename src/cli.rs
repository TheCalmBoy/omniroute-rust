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
    std::fs::read_to_string(pid_file()).ok()?.trim().parse().ok()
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
pub async fn serve(port: Option<u16>, host: Option<String>) -> anyhow::Result<()> {
    let mut config = Config::load(port).context("loading config")?;
    if let Some(h) = host {
        config.host = h;
    }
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
            config.opencode_free_url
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
    let addr = format!("{}:{}", config.host, config.port);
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
        state.api_keys.list().iter().any(|k| k.enabled),
        state.auth.is_default_password(),
    ) {
        tracing::warn!("{warning}");
        eprintln!("[SECURITY] WARNING: {warning}");
    }
    let app = crate::server::build_router(state.clone());
    std::fs::write(pid_file(), std::process::id().to_string()).ok();

    let listener = tokio::net::TcpListener::bind(&addr).await.context(format!("bind {addr}"))?;
    tracing::info!("omniroute-rust v{} listening on http://{}", crate::VERSION, addr);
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
    let _ = std::fs::remove_file(pid_file());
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
    match client.get(&url).timeout(Duration::from_secs(2)).send().await {
        Ok(r) => r.status().is_success(),
        Err(_) => false,
    }
}

/// `stop` — SIGTERM the pidfile pid, wait for exit.
pub async fn stop() -> anyhow::Result<()> {
    let Some(pid) = read_pid() else {
        return Err(anyhow!("no pidfile at {}", pid_file().display()));
    };
    if !pid_alive(pid) {
        let _ = std::fs::remove_file(pid_file());
        return Err(anyhow!("process {pid} not running"));
    }
    #[cfg(unix)]
    {
        let out = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .context("send SIGTERM")?;
        if !out.success() {
            return Err(anyhow!("failed to signal process {pid}"));
        }
        // Wait out the gateway's full drain grace (plus flush time)
        // before declaring it stopped; never claim success while the
        // process is still alive.
        let deadline = std::time::Instant::now() + shutdown_grace() + Duration::from_secs(5);
        while pid_alive(pid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if pid_alive(pid) {
            return Err(anyhow!(
                "process {pid} still running after SIGTERM + {}s grace; not stopped",
                shutdown_grace().as_secs()
            ));
        }
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .status().context("stop Windows gateway process")?;
        if !status.success() && pid_alive(pid) {
            return Err(anyhow!("failed to stop process {pid}"));
        }
    }
    let _ = std::fs::remove_file(pid_file());
    if !crate::is_json_output() {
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

/// `doctor` — validate config/data-dir/credentials.
pub async fn doctor() -> anyhow::Result<()> {
    let data_dir = resolve_data_dir();
    let mut checks: Vec<(String, bool, String)> = Vec::new();

    let writable = std::fs::create_dir_all(&data_dir).is_ok();
    checks.push(("data dir".into(), writable, data_dir.display().to_string()));

    // Sharing the TS gateway's data dir imports its providers and
    // writes Rust state into its install; name it when it happens
    // (only reachable via an explicit OMNIROUTE_DATA_DIR — a generic
    // DATA_DIR pointing there is ignored at resolution).
    let ts_shared = crate::config::is_ts_omniroute_data_dir(&data_dir);
    checks.push((
        "ts data dir sharing".into(),
        !ts_shared,
        if ts_shared {
            "data dir is the TypeScript OmniRoute dir — providers will be shared; \
             point OMNIROUTE_DATA_DIR at ~/.omniroute-rust"
                .into()
        } else {
            "not shared with TypeScript OmniRoute".into()
        },
    ));

    let connections =
        crate::server::providers_admin::ProviderConnectionStore::new(&data_dir)
            .all_unmasked();
    checks.push((
        "provider-connections.json".into(),
        true,
        format!(
            "{} connections{}",
            connections.len(),
            if connections.is_empty() {
                " (fresh install: none seeded)"
            } else {
                ""
            }
        ),
    ));

    let creds = crate::config::load_credentials_file(&data_dir);
    checks.push((
        "provider-credentials.json".into(),
        creds.is_ok(),
        match &creds {
            Ok(m) => format!("{} providers", m.len()),
            Err(e) => e.to_string(),
        },
    ));

    let cfg = Config::load(None);
    checks.push((
        "config load".into(),
        cfg.is_ok(),
        match &cfg {
            Ok(c) => format!("port {}, {} providers with keys", c.port, c.providers_with_keys().len()),
            Err(e) => e.to_string(),
        },
    ));

    if let Ok(c) = cfg {
        for p in c.providers_with_keys() {
            let e = c.effective_registry().get(&p).map(|x| x.format).unwrap();
            checks.push((format!("provider {p}"), true, format!("{e:?}")));
        }
    }

    if crate::is_json_output() {
        let arr: Vec<serde_json::Value> = checks
            .iter()
            .map(|(name, ok, detail)| serde_json::json!({"check": name, "ok": ok, "detail": detail}))
            .collect();
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({"checks": arr}))?);
        if checks.iter().all(|(_, ok, _)| *ok) {
            return Ok(());
        }
        return Err(anyhow!("doctor found problems"));
    }
    for (name, ok, detail) in &checks {
        println!("{:<6} {:<28} {}", if *ok { "OK" } else { "FAIL" }, name, detail);
    }
    if checks.iter().all(|(_, ok, _)| *ok) {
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

    if new_password.chars().count() < MIN {
        anyhow::bail!("password too short (min {MIN} chars)");
    }

    crate::server::security::reset_password(&data_dir, &new_password)
        .map_err(|e| anyhow::anyhow!("failed to write {}: {e}", data_dir.join("dashboard-auth.json").display()))?;

    println!("admin password updated ({} bytes written)", new_password.len());
    println!("  record: {}", data_dir.join("dashboard-auth.json").display());
    println!("  restart the gateway for the new password to take effect if it is already running");
    Ok(())
}

#[cfg(test)]
mod drain_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
