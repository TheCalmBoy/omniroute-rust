//! omniroute-rust entry point (parity: `bin/omniroute.mjs`).

use clap::{Parser, Subcommand};

#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser)]
#[command(
    name = "omniroute",
    version = omniroute_rust::VERSION_LONG,
    about = "OmniRoute AI gateway (Rust rewrite): one endpoint, multi-provider routing with quota-aware fallback"
)]
struct Cli {
    /// output format: table (default) or json
    #[arg(long, global = true, value_parser = ["table", "json"], default_value = "table")]
    output: String,

    /// API key for CLI queries. Prefer the OMNIROUTE_API_KEY env var:
    /// a --api-key value is visible in `ps` output to other local users.
    #[arg(long, global = true, value_name = "KEY", env = "OMNIROUTE_API_KEY", hide_env_values = true)]
    api_key: Option<String>,

    /// base URL of a running gateway (defaults to http://127.0.0.1:<port>)
    #[arg(long, global = true, value_name = "URL")]
    base_url: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Start the gateway (default subcommand)
    Serve {
        /// TCP port (defaults: --port > PORT env > [server] port in omniroute.toml > 20129)
        #[arg(long)]
        port: Option<u16>,
        /// bind address
        #[arg(long)]
        host: Option<String>,
        /// do not open a browser/dashboard window (the gateway never
        /// auto-opens one; accepted so supervisors such as the Tauri
        /// shell can pass it unconditionally)
        #[arg(long)]
        no_open: bool,
    },
    /// Show gateway status (pid + health)
    Status {
        /// TCP port (defaults: --port > pidfile > PORT env > 20129)
        #[arg(long)]
        port: Option<u16>,
    },
    /// Stop a running gateway (pidfile)
    Stop,
    /// List models from a running gateway
    Models {
        /// TCP port (defaults: --port > pidfile > PORT env > 20129)
        #[arg(long)]
        port: Option<u16>,
    },
    /// List providers from a running gateway (needs management auth:
    /// OMNIROUTE_API_KEY set to the master key, or an admin key)
    Providers {
        /// TCP port (defaults: --port > pidfile > PORT env > 20129)
        #[arg(long)]
        port: Option<u16>,
    },
    /// Show configured combos (from the local config file)
    Combos,
    /// Run the read-only MCP server over stdio (for MCP clients that spawn
    /// a local process; the gateway also serves POST /mcp over HTTP)
    Mcp,
    /// Validate config, data dir, and credentials
    Doctor {
        /// bind host to judge (defaults to the running gateway's
        /// recorded bind, else HOST/config): use the same value
        /// passed to `serve --host` to check that bind
        #[arg(long)]
        host: Option<String>,
    },
    /// Reset the dashboard admin password (parity: bin/reset-password.mjs)
    ResetPassword {
        /// New password (>= 8 chars). Omit to read it from stdin
        /// (preferred: an argv value is visible in `ps` output).
        #[arg(long)]
        password: Option<String>,
        /// Read the new password from stdin (whole stream)
        #[arg(long, conflicts_with = "password")]
        password_stdin: bool,
    },
}

// mimalloc option tuning, via the C API directly (the Rust
// wrapper does not expose option setters). Indices are the
// mi_option_e enum values, identical in mimalloc v2 and v3 for
// these three. set_default respects an operator's MIMALLOC_*
// environment override.
extern "C" {
    fn mi_option_set_default(option: i32, value: i64);
}
const MI_OPTION_ARENA_EAGER_COMMIT: i32 = 4;
const MI_OPTION_PURGE_DELAY: i32 = 15;
const MI_OPTION_ARENA_PURGE_MULT: i32 = 24;

fn main() {
    // Idle RSS is a product budget (<=150MB). mimalloc defaults
    // optimise for throughput: arenas are eagerly committed on
    // overcommit systems and freed memory lingers before purging,
    // so a dashboard burst left the gateway sitting ~100MB over
    // its warm footprint indefinitely (perf gate evidence).
    // Commit on demand and purge immediately instead; the
    // gateway is I/O-bound, so the extra page faults are noise.
    // (Setting MIMALLOC_* env vars here would be too late: the
    // allocator reads them on first allocation, before main.)
    unsafe {
        mi_option_set_default(MI_OPTION_ARENA_EAGER_COMMIT, 0);
        mi_option_set_default(MI_OPTION_PURGE_DELAY, 0);
        mi_option_set_default(MI_OPTION_ARENA_PURGE_MULT, 1);
    }
    // Cap runtime threads: the gateway is I/O-bound (async chat
    // dispatch) with a few blocking dashboard computes. Default
    // worker-per-core + 512 blocking threads multiplies allocator
    // arenas and stacks on many-core hosts for no throughput gain.
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(4);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(4)
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async_main());
}

async fn async_main() {
    // Secrets on argv are world-readable via /proc/<pid>/cmdline while
    // the process runs. The flags stay for script compatibility, but
    // never silently: point at the env/stdin routes instead.
    for arg in std::env::args_os().skip(1) {
        let arg = arg.to_string_lossy();
        if omniroute_rust::cli::argv_has_api_key([arg.clone().into_owned()]) {
            eprintln!("warning: --api-key on the command line is visible in ps output; use OMNIROUTE_API_KEY instead");
        }
        if arg == "--password" || arg.starts_with("--password=") {
            eprintln!("warning: --password on the command line is visible in ps output; use --password-stdin instead");
        }
    }
    let cli = Cli::parse();
    omniroute_rust::set_json_output(cli.output == "json");
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let explicit = |flag: &str| {
        argv.iter()
            .any(|arg| arg == flag || arg.starts_with(&format!("{flag}=")))
    };
    let base_url_ignored = cli.base_url.is_some()
        && !matches!(
            cli.command,
            Some(Command::Status { .. } | Command::Models { .. } | Command::Providers { .. })
        );
    let api_key_ignored = explicit("--api-key")
        && matches!(
            cli.command,
            Some(
                Command::Status { .. }
                    | Command::Stop
                    | Command::Combos
                    | Command::Mcp
                    | Command::Doctor { .. }
                    | Command::ResetPassword { .. }
            )
        );
    let output_ignored =
        explicit("--output") && matches!(cli.command, None | Some(Command::Serve { .. } | Command::Mcp));
    if base_url_ignored || api_key_ignored || output_ignored {
        let flag = if base_url_ignored {
            "--base-url (only status/models/providers consume it)"
        } else if api_key_ignored {
            "--api-key (this command does not consume it)"
        } else {
            "--output (serve/mcp do not consume it)"
        };
        eprintln!("error: {flag} would be silently ignored; refusing");
        std::process::exit(2);
    }

    // Routing diagnostics (candidate skips, fallbacks, cooldown probes) are
    // emitted through `tracing`; without a subscriber those records vanish and
    // an operator cannot see why a combo failed. Installed for the gateway
    // (and default) subcommand only, so CLI output stays clean.
    if matches!(cli.command, None | Some(Command::Serve { .. })) {
        init_tracing();
    }

    let result = match &cli.command {
        Some(Command::Serve { port, host, .. }) => omniroute_rust::cli::serve(*port, host.clone(), cli.api_key.clone()).await,
        Some(Command::Status { port }) => match omniroute_rust::cli::status(cli.base_url.clone(), *port).await {
            // Scripts/supervisors key off the exit code: not running or
            // unhealthy is a failure, not a successful status print.
            Ok(true) => Ok(()),
            Ok(false) => Err(anyhow::anyhow!("gateway not running or unhealthy")),
            Err(e) => Err(e),
        },
        Some(Command::Stop) => omniroute_rust::cli::stop().await,
        Some(Command::Models { port }) => omniroute_rust::cli::models(cli.base_url.clone(), *port, cli.api_key.clone()).await,
        Some(Command::Providers { port }) => {
            omniroute_rust::cli::providers(cli.base_url.clone(), *port, cli.api_key.clone()).await
        }
        Some(Command::Combos) => omniroute_rust::cli::combos().await,
        Some(Command::Mcp) => omniroute_rust::cli::mcp_stdio().await,
        Some(Command::Doctor { host }) => omniroute_rust::cli::doctor(host.clone()).await,
        Some(Command::ResetPassword { password, password_stdin }) => {
            omniroute_rust::cli::reset_password(password.clone(), *password_stdin)
        }
        None => {
            // default subcommand = serve
            omniroute_rust::cli::serve(None, None, cli.api_key.clone()).await
        }
    };

    if let Err(e) = result {
        let already_reported_json = omniroute_rust::is_json_output()
            && matches!(
                (&cli.command, format!("{e:#}").as_str()),
                (Some(Command::Doctor { .. }), "doctor found problems")
                    | (
                        Some(Command::Status { .. }),
                        "gateway not running or unhealthy"
                    )
            );
        if already_reported_json {
        } else if omniroute_rust::is_json_output() {
            eprintln!("{}", serde_json::json!({"error": format!("{e:#}")}));
        } else {
            eprintln!("error: {e:#}");
        }
        std::process::exit(1);
    }
}

/// Install the process-wide tracing subscriber.
///
/// Verbosity follows `RUST_LOG`, then `OMNIROUTE_LOG` from the process
/// environment or the `.env` layers `Config::load` reads (see
/// `config::configured_log_filter`), and defaults to `info`. An invalid
/// filter is reported and falls back to `info` instead of silently
/// swallowing the operator's setting. Safe to call once; a second call
/// is a no-op.
fn init_tracing() {
    use tracing_subscriber::{fmt, EnvFilter};
    let wanted = omniroute_rust::config::configured_log_filter();
    let filter = EnvFilter::try_new(&wanted).unwrap_or_else(|e| {
        eprintln!("warning: invalid log filter {wanted:?} ({e}); falling back to info");
        EnvFilter::new("info")
    });
    // Panics get a structured log line with the correlation id of
    // the request being served, instead of only the default payload.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let request_id = omniroute_rust::errors::CURRENT_REQUEST_ID
            .try_with(|id| id.clone())
            .unwrap_or_default();
        tracing::error!(
            request_id = %request_id,
            panic = %omniroute_rust::sanitize_log_field(&info.to_string()),
            "panic"
        );
        default_hook(info);
    }));
    let _ = fmt()
        // ANSI escapes only on a terminal: piped/journal logs stay
        // grep-able plain text.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_env_filter(filter)
        .with_target(true)
        .with_writer(std::io::stderr)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    #[test]
    fn serve_accepts_no_open_for_supervisors() {
        // The Tauri shell (#101) spawns `omniroute serve --port <p>
        // --no-open`; without the flag clap exits and the shell
        // restart-loops the gateway.
        let cli = Cli::try_parse_from(["omniroute", "serve", "--port", "20128", "--no-open"])
            .expect("serve --no-open must parse");
        match cli.command {
            Some(Command::Serve { port, no_open, .. }) => {
                assert_eq!(port, Some(20128));
                assert!(no_open);
            }
            _ => panic!("expected serve subcommand"),
        }
        let cli = Cli::try_parse_from(["omniroute", "serve"]).expect("bare serve parses");
        match cli.command {
            Some(Command::Serve { no_open, .. }) => assert!(!no_open),
            _ => panic!("expected serve subcommand"),
        }
    }
}
