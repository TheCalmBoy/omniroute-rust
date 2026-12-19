//! omniroute-rust entry point (parity: `bin/omniroute.mjs`).

use clap::{Parser, Subcommand};

#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser)]
#[command(
    name = "omniroute",
    version = omniroute_rust::VERSION,
    about = "OmniRoute AI gateway (Rust rewrite): one endpoint, multi-provider routing with quota-aware fallback"
)]
struct Cli {
    /// output format: table (default) or json
    #[arg(long, global = true, value_parser = ["table", "json"], default_value = "table")]
    output: String,

    #[arg(long, global = true, value_name = "KEY", env = "OMNIROUTE_API_KEY")]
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
        /// TCP port (defaults: --port > PORT env > 20129)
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
        #[arg(long, default_value_t = omniroute_rust::config::DEFAULT_PORT)]
        port: u16,
    },
    /// Stop a running gateway (pidfile)
    Stop,
    /// List models from a running gateway
    Models {
        #[arg(long, default_value_t = omniroute_rust::config::DEFAULT_PORT)]
        port: u16,
    },
    /// List providers from a running gateway
    Providers {
        #[arg(long, default_value_t = omniroute_rust::config::DEFAULT_PORT)]
        port: u16,
    },
    /// Show configured combos (from the local config file)
    Combos,
    /// Run the read-only MCP server over stdio (for MCP clients that spawn
    /// a local process; the gateway also serves POST /mcp over HTTP)
    Mcp,
    /// Validate config, data dir, and credentials
    Doctor,
    /// Reset the dashboard admin password (parity: bin/reset-password.mjs)
    ResetPassword {
        /// New password (>= 8 chars). Omit to read it from stdin.
        #[arg(long)]
        password: Option<String>,
        /// Read the new password from stdin (whole stream)
        #[arg(long)]
        password_stdin: bool,
    },
}

fn main() {
    // Return freed segments to the OS promptly instead of holding
    // them in allocator arenas: idle RSS is a product budget
    // (<=150MB), and dashboard bursts otherwise leave the gateway
    // sitting at several hundred MB. Respect an operator override.
    if std::env::var_os("MIMALLOC_PURGE_DELAY").is_none() {
        std::env::set_var("MIMALLOC_PURGE_DELAY", "0");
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
        .max_blocking_threads(8)
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async_main());
}

async fn async_main() {
    let cli = Cli::parse();
    omniroute_rust::set_json_output(cli.output == "json");

    // Routing diagnostics (candidate skips, fallbacks, cooldown probes) are
    // emitted through `tracing`; without a subscriber those records vanish and
    // an operator cannot see why a combo failed. Installed for the gateway
    // (and default) subcommand only, so CLI output stays clean.
    if matches!(cli.command, None | Some(Command::Serve { .. })) {
        init_tracing();
    }

    let result = match &cli.command {
        Some(Command::Serve { port, host, .. }) => omniroute_rust::cli::serve(*port, host.clone()).await,
        Some(Command::Status { port }) => {
            let _ = omniroute_rust::cli::status(*port).await;
            Ok(())
        }
        Some(Command::Stop) => omniroute_rust::cli::stop().await,
        Some(Command::Models { port }) => omniroute_rust::cli::models(cli.base_url.clone(), *port, cli.api_key.clone()).await,
        Some(Command::Providers { port }) => {
            omniroute_rust::cli::providers(cli.base_url.clone(), *port, cli.api_key.clone()).await
        }
        Some(Command::Combos) => omniroute_rust::cli::combos().await,
        Some(Command::Mcp) => omniroute_rust::cli::mcp_stdio().await,
        Some(Command::Doctor) => omniroute_rust::cli::doctor().await,
        Some(Command::ResetPassword { password, password_stdin }) => {
            omniroute_rust::cli::reset_password(password.clone(), *password_stdin)
        }
        None => {
            // default subcommand = serve
            omniroute_rust::cli::serve(None, None).await
        }
    };

    if let Err(e) = result {
        eprintln!("error: {e:#}");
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
    let _ = fmt()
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
