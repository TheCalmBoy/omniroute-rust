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
    let app = crate::server::build_router(state.clone());
    std::fs::write(pid_file(), std::process::id().to_string()).ok();

    let listener = tokio::net::TcpListener::bind(&addr).await.context(format!("bind {addr}"))?;
    tracing::info!("omniroute-rust v{} listening on http://{}", crate::VERSION, addr);
    // TCP_NODELAY on every accepted socket: with Nagle left on, a small
    // first SSE frame (headers + first token) waits for the client's ACK
    // of the previous segment — measured ~40ms held on loopback, the
    // classic Nagle/delayed-ACK stall. Streaming tokens are exactly the
    // small, latency-sensitive writes Nagle hurts.
    use axum::serve::ListenerExt;
    let listener = listener.tap_io(|stream| {
        let _ = stream.set_nodelay(true);
    });
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("server run")?;
    // Flush the last few seconds of budget accounting before leaving; the
    // background saver already wrote the rest.
    let _ = crate::opencode_free_budget::save_disk(&state.config.data_dir);
    let _ = crate::opencode_free::save_sessions_disk(
        &state.config.data_dir,
        &state.config.opencode_free_session_memo_file,
    );
    let _ = std::fs::remove_file(pid_file());
    Ok(())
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
    let client = reqwest::Client::new();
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
        for _ in 0..50 {
            if !pid_alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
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
    let client = reqwest::Client::new();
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
        return Ok(());
    }
    if !status.is_success() {
        return Err(anyhow!("HTTP {status}: {text}"));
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
    let client = reqwest::Client::new();
    let mut req = client.get(&url).timeout(Duration::from_secs(10));
    if let Some(k) = api_key
        .or_else(|| std::env::var("OMNIROUTE_API_KEY").ok())
        .filter(|k| crate::config::is_usable_api_key(k))
    {
        req = req.bearer_auth(k.trim());
    }
    let resp = req.send().await.context("GET /v1/providers")?;
    let text = crate::upstream::executor::read_response_text_capped(
        resp,
        crate::upstream::executor::MAX_CATALOG_BODY_BYTES,
    )
    .await?;
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::json!({}));
    if crate::is_json_output() {
        println!("{}", serde_json::to_string_pretty(&v)?);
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
        return Ok(());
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
