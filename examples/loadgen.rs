//! Load generator used for gateway benchmarking.
//!
//! Usage:
//!   cargo run --release --example loadgen -- \
//!     --url http://127.0.0.1:20139/v1/chat/completions \
//!     --concurrency 32 --duration 8 --warmup 2 --mode json|sse|get \
//!     --api-key bench-master --model "openai-compatible-bench/mock-model"
//!
//! Closed-loop: exactly `--concurrency` workers, each issuing its next
//! request only after the previous response body has been fully drained
//! (and, for SSE, the terminal `[DONE]` seen). A warmup phase runs first
//! and is excluded from the results; rps is computed over the actual
//! measured elapsed time, not the nominal duration. The previous
//! wave-barrier form measured headers only, let one slow request stall a
//! whole wave (coordinated omission), and divided by the nominal duration
//! — it did not measure what the benchmark claimed.
//!
//! Prints: requests, RPS, p50/p95/p99 latency (ms, body-inclusive), errors.

use clap::Parser;
use futures::StreamExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser)]
struct Args {
    #[arg(long)]
    url: String,
    #[arg(long, default_value_t = 32)]
    concurrency: usize,
    /// Measured phase length in seconds (warmup excluded).
    #[arg(long, default_value_t = 8.0)]
    duration: f64,
    /// Warmup phase length in seconds; results are discarded.
    #[arg(long, default_value_t = 2.0)]
    warmup: f64,
    /// json | sse | get (GET, no body — for /healthz style probes)
    #[arg(long, default_value = "json")]
    mode: String,
    #[arg(long)]
    api_key: Option<String>,
    #[arg(long, default_value = "openai-compatible-bench/mock-model")]
    model: String,
    /// Per-request timeout in seconds; a hung gateway counts as an error
    /// instead of stalling a worker forever.
    #[arg(long, default_value_t = 30.0)]
    timeout: f64,
}

struct Sample {
    ok: bool,
    latency: Duration,
}

async fn one(client: &reqwest::Client, args: &Args, url: &str, body: &Value) -> Sample {
    let started = Instant::now();
    let mut req = if args.mode == "get" {
        client.get(url)
    } else {
        client.post(url).json(body)
    };
    if let Some(k) = &args.api_key {
        req = req.bearer_auth(k);
    }
    let ok = match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            // Drain the whole body: latency and throughput must include it,
            // and an undrained body would also pin the connection.
            let mut stream = resp.bytes_stream();
            let mut tail: Vec<u8> = Vec::new();
            let mut done = args.mode != "sse";
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(bytes) => {
                        if !done {
                            // [DONE] may straddle a chunk boundary; keep a
                            // small tail so the marker is never missed.
                            tail.extend_from_slice(&bytes);
                            if tail.windows(6).any(|w| w == b"[DONE]") {
                                done = true;
                            }
                            let keep = tail.len().saturating_sub(5);
                            tail.drain(..keep);
                        }
                    }
                    Err(_) => {
                        done = false;
                        break;
                    }
                }
            }
            done
        }
        _ => false,
    };
    Sample {
        ok,
        latency: started.elapsed(),
    }
}

async fn run_phase(
    client: &reqwest::Client,
    args: &Arc<Args>,
    url: &Arc<String>,
    body: &Arc<Value>,
    seconds: f64,
    collect: bool,
) -> (Vec<Sample>, Duration) {
    let stop = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let mut workers = Vec::new();
    for _ in 0..args.concurrency.max(1) {
        let (client, args, url, body, stop) = (
            client.clone(),
            Arc::clone(args),
            Arc::clone(url),
            Arc::clone(body),
            Arc::clone(&stop),
        );
        workers.push(tokio::spawn(async move {
            // Per-worker samples: no shared lock on the hot path.
            let mut mine = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                let sample = one(&client, &args, &url, &body).await;
                if collect {
                    mine.push(sample);
                }
            }
            mine
        }));
    }
    tokio::time::sleep(Duration::from_secs_f64(seconds.max(0.0))).await;
    stop.store(true, Ordering::Relaxed);
    let mut samples = Vec::new();
    for worker in workers {
        if let Ok(mine) = worker.await {
            samples.extend(mine);
        }
    }
    (samples, started.elapsed())
}

#[tokio::main]
async fn main() {
    let args = Arc::new(Args::parse());
    let url = Arc::new(args.url.trim_end_matches('/').to_string());
    let body = Arc::new(if args.mode == "get" {
        Value::Null
    } else {
        json!({
            "model": args.model,
            "stream": args.mode == "sse",
            "messages": [{"role": "user", "content": "Say hello."}],
            "max_tokens": 64
        })
    });
    let client = reqwest::Client::builder()
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(args.concurrency)
        .timeout(Duration::from_secs_f64(args.timeout.max(0.1)))
        .build()
        .unwrap();

    if args.warmup > 0.0 {
        run_phase(&client, &args, &url, &body, args.warmup, false).await;
    }
    let (samples, elapsed) = run_phase(&client, &args, &url, &body, args.duration, true).await;

    let total = samples.len();
    let ok_count = samples.iter().filter(|s| s.ok).count();
    let mut lat: Vec<f64> = samples
        .iter()
        .map(|s| s.latency.as_secs_f64() * 1000.0)
        .collect();
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pct = |p: usize| -> f64 {
        if lat.is_empty() {
            0.0
        } else {
            lat[(lat.len() - 1).min((p * lat.len()) / 100)]
        }
    };
    let out = json!({
        "mode": args.mode,
        "concurrency": args.concurrency,
        "warmup_s": args.warmup,
        "duration_s": format!("{:.3}", elapsed.as_secs_f64()),
        "requests": total,
        "ok": ok_count,
        "errors": total - ok_count,
        "rps": format!("{:.1}", ok_count as f64 / elapsed.as_secs_f64()),
        "p50_ms": format!("{:.2}", pct(50)),
        "p95_ms": format!("{:.2}", pct(95)),
        "p99_ms": format!("{:.2}", pct(99)),
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
