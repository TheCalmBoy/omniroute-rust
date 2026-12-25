// Pedro-scale fixture builder: offline, deterministic, secret-free.
//
// Writes a complete omniroute data dir (JSON documents + history.db)
// plus fixture-manifest.json from a tier + seed integer. Realistic
// tier decides (174 accounts / 283,000 history rows); gate tier is
// guardrail only (250 / 400,000). Companion tiers: empty, corrupt,
// malformed, corrupt-settings.
//
// Hard rules: generated canary values only (FIXTURE-CANARY-<n>),
// loopback/unroutable base URLs only, exact counts and messy-category
// floors asserted, refuses a non-empty dir without --wipe, never
// dials anything. History schema is created by production code
// (HistoryWriter::start), then rows bulk-inserted in one transaction
// with columns discovered via PRAGMA table_info.

use omniroute_rust::history::HistoryWriter;
use omniroute_rust::server::combos_admin::ManagedCombo;
use omniroute_rust::server::providers_admin::ProviderConnection;
use omniroute_rust::server::proxies_admin::{Proxy, ProxyKind};
use omniroute_rust::server::security::{
    ApiKeyEntry, DashboardAuth, PASSWORD_KDF, PASSWORD_PBKDF2_ITERATIONS,
};
use omniroute_rust::server::settings::Settings;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

// Epoch anchors to generation time (see run_at): a frozen epoch ages
// past the 30-day history retention window and boot prune cuts the
// seeded history. History/audit spread stays inside 29 days.
const HISTORY_SPREAD_DAYS: u128 = 29;
const DAY_MS: u128 = 86_400_000;
pub const FIXTURE_PASSWORD: &str = "fixture-only-password-2026";

#[derive(Clone, Copy, PartialEq)]
pub enum Tier {
    Realistic,
    Gate,
    Empty,
    Corrupt,
    Malformed,
    CorruptSettings,
}

struct Counts {
    accounts: usize,
    models: usize,
    combos: usize,
    history: usize,
    keys: usize,
    proxies: usize,
    aliases: usize,
    prefixes: usize,
    audit: usize,
}

fn counts(tier: Tier) -> Counts {
    match tier {
        Tier::Realistic => Counts {
            accounts: 174,
            models: 2_000,
            combos: 20,
            history: 283_000,
            keys: 40,
            proxies: 60,
            aliases: 50,
            prefixes: 30,
            audit: 20_000,
        },
        Tier::Gate => Counts {
            accounts: 250,
            models: 10_000,
            combos: 35,
            history: 400_000,
            keys: 60,
            proxies: 100,
            aliases: 80,
            prefixes: 50,
            audit: 30_000,
        },
        _ => Counts {
            accounts: 0,
            models: 0,
            combos: 0,
            history: 0,
            keys: 0,
            proxies: 0,
            aliases: 0,
            prefixes: 0,
            audit: 0,
        },
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

struct Builder {
    seed: u64,
    epoch_ms: u128,
    out: PathBuf,
    rng: Rng,
    canaries: Vec<Value>,
    categories: BTreeMap<String, usize>,
    rejected: Vec<Value>,
}

impl Builder {
    fn canary(&mut self, kind: &str) -> String {
        let n = self.canaries.len() + 1;
        let marker = format!("FIXTURE-CANARY-{n}");
        let value = format!(
            "sk-{marker}-{}",
            &sha256_hex(&format!("{}-{n}", self.seed))[..16]
        );
        self.canaries
            .push(json!({"marker": marker, "kind": kind, "sha256": sha256_hex(&value)}));
        value
    }
    fn tag(&mut self, category: &str) {
        *self.categories.entry(category.to_string()).or_insert(0) += 1;
    }
    fn write_doc(&self, name: &str, value: &Value) -> Result<(), String> {
        let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        write_0600(&self.out.join(name), &text)
    }
}

fn write_0600(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

const PROVIDERS: usize = 36;

fn provider_id(i: usize) -> String {
    format!("fx{i:02}")
}

fn messy_name(i: usize) -> String {
    match i {
        0 => "duplicate name".into(),
        1 => "duplicate name".into(),
        2 => "x".repeat(200),
        3 => "اسم عربي RTL".into(),
        4 => "emoji 🚀 account".into(),
        5 => "<img src=x onerror=alert(1)>".into(),
        6 => "quote\"backslash\\newline\nname".into(),
        7 => String::new(),
        _ => format!("fixture account {i}"),
    }
}

fn build_accounts(b: &mut Builder, c: &Counts) -> Result<Vec<Value>, String> {
    let mut rows = Vec::with_capacity(c.accounts);
    let mut models_left = c.models;
    for i in 0..c.accounts {
        let mut conn = ProviderConnection::default();
        let free_lane = i % 20 == 0; // >=5%
        if free_lane {
            conn.provider = "opencode".into();
            conn.free_lane_account = true;
            b.tag("free_lane_designated");
            if i == 0 {
                b.tag("free_lane_no_credential");
            }
        } else {
            conn.provider = provider_id(i % PROVIDERS);
            conn.custom_kind = Some("openai".into());
        }
        conn.id = if i < 3 {
            b.tag("padded_id");
            format!("  conn-{i:04}  ")
        } else {
            format!("conn-{i:04}")
        };
        conn.name = messy_name(i);
        if !(free_lane && i == 0) {
            conn.api_key = Some(b.canary("provider_key"));
        }
        if i % 6 == 0 {
            conn.enabled = false;
            b.tag("disabled");
        }
        if i % 10 == 1 {
            b.tag("expired_or_quota_exhausted");
        }
        if i % 10 == 2 {
            // erroring shapes cycle 401/403/404/429/billing in name tag
            let shape = [401, 403, 404, 429, 402][(i / 10) % 5];
            conn.name = format!("{} [probe-{shape}]", conn.name);
            b.tag("erroring");
            b.tag(&format!("probe_{shape}"));
        }
        if i < 3 {
            conn.oauth.access_token = Some(b.canary("oauth_access"));
            conn.oauth.refresh_token = Some(b.canary("oauth_refresh"));
            conn.oauth.expires_at = Some((b.epoch_ms + DAY_MS) as u64);
            b.tag("oauth_shaped");
        }
        if (3..6).contains(&i) {
            conn.allow_internal = Some(true);
            conn.base_url = Some("http://127.0.0.1:9/v1".into());
            b.tag("allow_internal");
        } else if (6..9).contains(&i) {
            conn.allow_internal_inferred = true;
            conn.enabled = false;
            conn.base_url = Some("http://127.0.0.1:9/v1".into());
            b.tag("inferred_stamp");
        } else {
            conn.base_url = Some(format!("https://{}.fixture.test/v1", conn.provider));
        }
        // exact model total distributed across accounts
        let remaining_accounts = c.accounts - i;
        let take = if remaining_accounts == 1 {
            models_left
        } else {
            (models_left / remaining_accounts).max(1).min(models_left)
        };
        models_left -= take;
        let start = c.models - models_left - take;
        conn.model_list = (0..take)
            .map(|j| {
                let m = start + j;
                match m % 997 {
                    0 => format!("very-long-model-id-{}-{}", "x".repeat(80), m),
                    1 => format!("vendor/model:{m}"),
                    2 => format!("stale-404-model-{m}"),
                    _ => format!("model-{m:05}"),
                }
            })
            .collect();
        if i % 17 == 0 && !conn.model_list.is_empty() {
            conn.hidden_models = vec![conn.model_list[0].clone()];
            b.tag("hidden_model");
        }
        conn.created_at_ms = b.epoch_ms - (i as u128 % 90) * DAY_MS;
        let mut value = serde_json::to_value(&conn).map_err(|e| e.to_string())?;
        if i == 10 {
            // unknown extra field: forward-compat row
            if let Value::Object(map) = &mut value {
                map.insert("fixture_unknown_extra".into(), json!({"kept": true}));
            }
            b.tag("unknown_extra_field");
        }
        rows.push(value);
    }
    assert_eq!(models_left, 0, "model distribution must be exact");
    Ok(rows)
}

fn build_keys(b: &mut Builder, c: &Counts) -> Result<Vec<Value>, String> {
    let mut rows = Vec::with_capacity(c.keys);
    for i in 0..c.keys {
        let (role, key_type) = match i % 8 {
            0 => ("admin", "admin"), // legacy full, marked dangerous in manifest
            1 => ("operator", "standard"),
            2 => ("helper", "restricted"),
            3 => ("read-only", "restricted"),
            4 => ("full", "standard"),
            _ => ("", "standard"),
        };
        if i % 8 == 0 {
            b.tag("key_legacy_full");
        }
        if i % 8 == 2 {
            b.tag("key_helper");
        }
        if i % 8 == 3 {
            b.tag("key_read_only");
        }
        let entry = ApiKeyEntry {
            id: format!("key-{i:03}"),
            name: format!("fixture key {i}"),
            key: b.canary("gateway_key"),
            model_access_mode: if i % 8 == 2 || i % 8 == 3 {
                "restricted".into()
            } else {
                "all".into()
            },
            allowed_models: vec![],
            allowed_combos: vec![],
            allowed_providers: vec![],
            role: role.into(),
            enabled: i % 13 != 5, // revoked/disabled rows
            no_log: false,
            allow_usage_command: i % 8 == 3,
            usage_limit_enabled: i % 5 == 0,
            daily_usage_limit_usd: if i % 5 == 0 { Some(0.0) } else { None },
            weekly_usage_limit_usd: None,
            chaos_mode_enabled: false,
            key_type: key_type.into(),
            expires_at_ms: match i % 11 {
                4 => Some(b.epoch_ms - DAY_MS),         // expired
                6 => Some(b.epoch_ms + 12 * 3_600_000), // expiring <24h
                7 => Some(b.epoch_ms + 90 * DAY_MS),    // 90-day preselect shape
                _ => None,
            },
            cost_usd: (i % 7) as f64,
            daily_spent_usd: 0.0,
            weekly_spent_usd: 0.0,
            spend_day: 0,
            spend_week: 0,
            unpriced_requests: 0,
            created_at_ms: b.epoch_ms - DAY_MS,
            last_used_at_ms: None,
            total_requests: (i * 10) as u64,
        };
        if i % 11 == 4 {
            b.tag("key_expired");
        }
        if i % 13 == 5 {
            b.tag("key_revoked");
        }
        rows.push(serde_json::to_value(&entry).map_err(|e| e.to_string())?);
    }
    Ok(rows)
}

fn build_combos(b: &mut Builder, c: &Counts) -> Result<Vec<Value>, String> {
    let strategies = [
        "priority",
        "round-robin",
        "weighted",
        "random",
        "least-used",
        "p2c",
        "cost-optimized",
        "context-optimized",
        "lkgp",
        "smart",
    ];
    let mut rows = Vec::with_capacity(c.combos);
    for i in 0..c.combos {
        let members = match i {
            0 => 1,
            1 => 12,
            _ => 2 + (i % 5),
        };
        if i == 0 {
            b.tag("combo_single_member");
        }
        if i == 1 {
            b.tag("combo_many_members");
        }
        if i == 2 {
            b.tag("combo_dead_member");
        }
        let providers: Vec<String> = (0..members)
            .map(|j| {
                if i == 2 && j == 0 {
                    "fx00/model-00002".into() // stale-404 member
                } else {
                    format!(
                        "{}/model-{:05}",
                        provider_id((i + j) % PROVIDERS),
                        (i * 13 + j) % 2000
                    )
                }
            })
            .collect();
        let combo = ManagedCombo {
            id: format!("combo-{i:02}"),
            name: format!("fixture-combo-{i}"),
            description: None,
            strategy: Some(strategies[i % strategies.len()].into()),
            providers,
            models: vec![],
            targets: vec![],
            enabled: i % 9 != 4,
            default_model: None,
            tags: vec![],
            max_retries: 0,
            retry_delay_ms: 0,
            failover_on_429: true,
            created_at_ms: b.epoch_ms - DAY_MS,
        };
        rows.push(serde_json::to_value(&combo).map_err(|e| e.to_string())?);
    }
    Ok(rows)
}

fn build_proxies(b: &mut Builder, c: &Counts) -> Value {
    let mut proxies = Vec::with_capacity(c.proxies);
    for i in 0..c.proxies {
        let (kind, url) = match i % 4 {
            0 => (ProxyKind::Http, format!("http://127.0.0.1:{}", 18080 + i)),
            1 => (
                ProxyKind::Socks5,
                format!("socks5h://127.0.0.1:{}", 19080 + i),
            ),
            2 => (
                ProxyKind::Http,
                format!("http://proxy-{i}.fixture.test:8080"),
            ),
            _ => (
                ProxyKind::CfRelay,
                format!("https://relay-{i}.fixture.test"),
            ),
        };
        if i % 7 == 3 {
            b.tag("proxy_dead");
        }
        if i % 6 == 5 {
            b.tag("proxy_hanging_shaped");
        }
        proxies.push(Proxy {
            id: format!("proxy-{i:03}"),
            name: format!("fixture proxy {i}"),
            kind,
            url,
            username: Some(format!("fixture-user-{i}")),
            password: Some(b.canary("proxy_password")),
            relay_token: None,
            enabled: i % 7 != 3,
            last_ok_ms: if i % 7 == 3 {
                None
            } else {
                Some(b.epoch_ms as u64)
            },
            last_error: if i % 7 == 3 {
                Some("connection refused (fixture)".into())
            } else {
                None
            },
            latency_ms: Some(10 + (i % 90) as u64),
        });
    }
    let mut account_proxies = Map::new();
    for i in 0..c.accounts.min(c.proxies) {
        if i % 3 == 0 {
            account_proxies.insert(
                format!("conn-{i:04}"),
                json!(format!("proxy-{:03}", i % c.proxies.max(1))),
            );
            b.tag("proxy_pinned");
        }
    }
    json!({
        "proxies": proxies,
        "provider_proxies": {},
        "account_proxies": account_proxies,
        "proxies_enabled": true,
    })
}

fn dashboard_auth(seed: u64, epoch_ms: u128) -> Value {
    let salt = sha256_hex(&format!("fixture-salt-{seed}"))[..32].to_string();
    let mut out = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(PASSWORD_PBKDF2_ITERATIONS).unwrap(),
        salt.as_bytes(),
        FIXTURE_PASSWORD.as_bytes(),
        &mut out,
    );
    let auth = DashboardAuth {
        salt,
        password_sha256: hex(&out),
        created_at_ms: epoch_ms,
        kdf: Some(PASSWORD_KDF.into()),
        kdf_iterations: Some(PASSWORD_PBKDF2_ITERATIONS),
        default_password: false,
        redacted_placeholder: false,
    };
    serde_json::to_value(&auth).unwrap_or(Value::Null)
}

fn build_history(b: &mut Builder, c: &Counts) -> Result<(), String> {
    // Production creates schema/triggers/indexes; builder bulk-inserts.
    let writer = HistoryWriter::start(b.out.clone(), 3650);
    writer.flush();
    drop(writer);
    let db = b.out.join("history.db");
    let mut conn = rusqlite::Connection::open(&db).map_err(|e| e.to_string())?;
    let columns: Vec<String> = {
        let mut stmt = conn
            .prepare("PRAGMA table_info(history)")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    {
        let cols: Vec<&str> = columns
            .iter()
            .map(|s| s.as_str())
            .filter(|c| *c != "id")
            .collect();
        let placeholders: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
        let sql = format!(
            "INSERT INTO history ({}) VALUES ({})",
            cols.join(","),
            placeholders.join(",")
        );
        let mut stmt = tx.prepare(&sql).map_err(|e| e.to_string())?;
        for i in 0..c.history {
            let day = (b.rng.below(HISTORY_SPREAD_DAYS as u64)) as u128;
            let mut ts = b.epoch_ms - day * DAY_MS + (b.rng.below(86_400_000) as u128);
            if i % 50_000 == 0 && i > 0 {
                ts = b.epoch_ms + DAY_MS; // future-skewed
                b.tag("history_future_skewed");
            }
            if i % 10_000 == 0 && i > 0 {
                ts = b.epoch_ms - DAY_MS; // duplicate timestamps
                b.tag("history_duplicate_ts");
            }
            let status = match i % 20 {
                0 => 429,
                1 => 500,
                2 => 404,
                3 => 401,
                _ => 200,
            };
            if status != 200 {
                b.tag("history_failed");
            }
            let provider = provider_id(i % PROVIDERS);
            let model = format!("model-{:05}", i % c.models.max(1));
            let values: Vec<rusqlite::types::Value> = cols
                .iter()
                .map(|col| match *col {
                    "v" => 1i64.into(),
                    "seq" => (i as i64).into(),
                    "boot" => (b.epoch_ms as i64).into(),
                    "ts_ms" => (ts as i64).into(),
                    "model" => model.clone().into(),
                    "combo" => {
                        if i % 3 == 0 {
                            format!("fixture-combo-{}", i % c.combos.max(1)).into()
                        } else {
                            rusqlite::types::Value::Null
                        }
                    }
                    "combo_known" => 1i64.into(),
                    "routed_model" => format!("{provider}/{model}").into(),
                    "provider" => provider.clone().into(),
                    "account" => format!("fixture account {}", i % c.accounts.max(1)).into(),
                    "requester" => format!("fixture key {}", i % c.keys.max(1)).into(),
                    "endpoint" => "/v1/chat/completions".to_string().into(),
                    "status" => (status as i64).into(),
                    "latency_ms" => (50 + b.rng.below(2000) as i64).into(),
                    "tokens_saved" => {
                        if i % 4 == 0 {
                            100i64.into()
                        } else {
                            0i64.into()
                        }
                    }
                    "compressed" => ((i % 4 == 0) as i64).into(),
                    "prompt_tokens" => (100 + b.rng.below(4000) as i64).into(),
                    "completion_tokens" => (50 + b.rng.below(2000) as i64).into(),
                    "stream" => ((i % 2 == 0) as i64).into(),
                    "cache_read_tokens" | "cache_write_tokens" | "reasoning_tokens" => 0i64.into(),
                    "neurons" => 0.0f64.into(),
                    "request_id" => format!("fixture-req-{i}").into(),
                    "is_fallback" => {
                        if i % 9 == 0 {
                            1i64.into()
                        } else {
                            rusqlite::types::Value::Null
                        }
                    }
                    _ => rusqlite::types::Value::Null,
                })
                .collect();
            stmt.execute(rusqlite::params_from_iter(values.iter()))
                .map_err(|e| e.to_string())?;
            if i % 5 == 0 {
                b.tag("history_tool_call_shaped");
            }
        }
    }
    {
        let mut stmt = tx
            .prepare("INSERT INTO audit (ts_ms, action, detail, ok, actor, ip, request_id) VALUES (?1,?2,?3,?4,?5,?6,?7)")
            .map_err(|e| e.to_string())?;
        for i in 0..c.audit {
            stmt.execute(rusqlite::params![
                (b.epoch_ms - (i as u128 % HISTORY_SPREAD_DAYS) * DAY_MS) as i64,
                format!("fixture.action.{}", i % 12),
                format!("fixture audit row {i}"),
                (i % 17 != 0) as i64,
                "operator-session",
                "127.0.0.1",
                format!("fixture-audit-{i}"),
            ])
            .map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    let history_rows: i64 = conn
        .query_row("SELECT count(*) FROM history", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let audit_rows: i64 = conn
        .query_row("SELECT count(*) FROM audit", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if history_rows as usize != c.history || audit_rows as usize != c.audit {
        return Err(format!(
            "history count mismatch: {history_rows}/{} audit {audit_rows}/{}",
            c.history, c.audit
        ));
    }
    Ok(())
}

fn assert_floors(b: &Builder, c: &Counts) -> Result<(), String> {
    if c.accounts == 0 {
        return Ok(());
    }
    let need = [
        ("disabled", c.accounts * 15 / 100),
        ("expired_or_quota_exhausted", c.accounts * 10 / 100),
        ("erroring", c.accounts * 5 / 100),
        ("free_lane_designated", c.accounts * 5 / 100),
        ("oauth_shaped", 3),
        ("allow_internal", 3),
        ("inferred_stamp", 3),
        ("padded_id", 3),
    ];
    for (name, floor) in need {
        let got = b.categories.get(name).copied().unwrap_or(0);
        if got < floor {
            return Err(format!("category floor {name}: {got} < {floor}"));
        }
    }
    for shape in [401, 403, 404, 429, 402] {
        if b.categories
            .get(&format!("probe_{shape}"))
            .copied()
            .unwrap_or(0)
            == 0
        {
            return Err(format!("probe shape {shape} missing"));
        }
    }
    Ok(())
}

fn has_live_component(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str() == ".omniroute-rust")
}

/// Refuse any output that is, is inside, or resolves through a symlink
/// into a live gateway data dir. Checks the lexical path (any
/// `.omniroute-rust` component, not just the final one) and the
/// canonicalized existing ancestor plus the not-yet-existing suffix, so
/// `link-to-live/sub`, `link-to-live` itself, and `.omniroute-rust/sub`
/// are all refused before anything is wiped or written. A symlinked
/// output dir is refused outright: seeding through it would write (and
/// --wipe would delete) wherever it points.
fn guard_output(out: &Path) -> Result<(), String> {
    let refuse = || {
        Err(format!(
            "refusing to seed a live gateway data dir: {}",
            out.display()
        ))
    };
    // A `..` component makes the lexical path lie about where seeding
    // (and --wipe) actually lands: `innocent/..` is the parent dir,
    // `link/../x` resolves through the link target's parent, and the
    // ancestor walk below cannot reconstruct a suffix across `..`.
    // Refuse it outright instead of trying to normalize safely.
    if out.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!(
            "refusing output path with .. component: {}",
            out.display()
        ));
    }
    // Bare `.` / `./` is the current dir and `/` is the filesystem
    // root: wiping either is never a fixture. (A leading `./fixture`
    // is fine; only a path with no normal component is refused.)
    if !out.components().any(|c| matches!(c, Component::Normal(_))) {
        return Err(format!(
            "refusing output path with no directory name: {}",
            out.display()
        ));
    }
    if has_live_component(out) {
        return refuse();
    }
    if std::fs::symlink_metadata(out)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(format!("refusing symlinked output dir {}", out.display()));
    }
    let absolute = if out.is_absolute() {
        out.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(out)
    };
    if has_live_component(&absolute) {
        return refuse();
    }
    let mut ancestor: &Path = &absolute;
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if ancestor.exists() {
            let resolved = std::fs::canonicalize(ancestor).map_err(|e| e.to_string())?;
            let mut full = resolved;
            for part in suffix.iter().rev() {
                full.push(part);
            }
            if has_live_component(&full) {
                return refuse();
            }
            // Resolved root or home dir (e.g. via a symlinked parent
            // plus an innocent name that canonicalizes back) is never
            // a fixture target either.
            if full.parent().is_none()
                || std::env::var_os("HOME")
                    .and_then(|h| std::fs::canonicalize(h).ok())
                    .map(|h| h == full)
                    .unwrap_or(false)
            {
                return Err(format!(
                    "refusing output path resolving to root or home: {}",
                    out.display()
                ));
            }
            break;
        }
        match ancestor.file_name() {
            Some(name) => {
                suffix.push(name.to_os_string());
                ancestor = ancestor.parent().unwrap_or(Path::new("/"));
            }
            None => break,
        }
    }
    Ok(())
}

pub fn run(tier: Tier, seed: u64, out: &Path, wipe: bool) -> Result<Value, String> {
    let epoch_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    run_at(tier, seed, out, wipe, epoch_ms)
}

pub fn run_at(
    tier: Tier,
    seed: u64,
    out: &Path,
    wipe: bool,
    epoch_ms: u128,
) -> Result<Value, String> {
    // Lookbacks reach 89 days (created_at) and casts target i64/u64;
    // a tiny/huge --epoch-ms must fail named, not underflow-panic.
    if epoch_ms < 90 * DAY_MS || epoch_ms > i64::MAX as u128 - 90 * DAY_MS {
        return Err(format!("epoch_ms {epoch_ms} out of supported range"));
    }
    guard_output(out)?;
    if out.exists() {
        let non_empty = std::fs::read_dir(out)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false);
        if non_empty && !wipe {
            return Err(format!(
                "refusing non-empty dir {} without --wipe",
                out.display()
            ));
        }
        if non_empty && wipe {
            for entry in std::fs::read_dir(out).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let is_symlink = entry.file_type().map(|t| t.is_symlink()).unwrap_or(false);
                if !is_symlink && entry.path().is_dir() {
                    std::fs::remove_dir_all(entry.path()).map_err(|e| e.to_string())?;
                } else {
                    std::fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
                }
            }
        }
    }
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let c = counts(tier);
    let mut b = Builder {
        seed,
        epoch_ms,
        out: out.to_path_buf(),
        rng: Rng(seed.max(1) ^ 0x9e37_79b9_7f4a_7c15),
        canaries: vec![],
        categories: BTreeMap::new(),
        rejected: vec![],
    };
    let started = std::time::Instant::now();

    match tier {
        Tier::Corrupt => {
            write_0600(&out.join("history.db"), "not-a-sqlite-database-truncated")?;
            b.write_doc("provider-connections.json", &json!([{"id": "x"}]))?;
            b.rejected
                .push(json!({"row": "history.db", "reason": "truncated/corrupt companion seed"}));
        }
        Tier::Malformed => {
            let rows = json!([
                {"id": "dup", "provider": "fx00", "name": "a"},
                {"id": "dup", "provider": "fx00", "name": "duplicate id 409 shape"},
                {"provider": 42, "name": "wrong type"},
                {"name": "missing required provider"},
                {"id": "big", "provider": "fx00", "name": "x".repeat(100_000)},
            ]);
            b.write_doc("malformed-import.json", &rows)?;
            b.rejected.push(json!({"rows": 5, "reason": "malformed-import companion seed; per-row outcomes required, no partial silent apply"}));
        }
        Tier::CorruptSettings => {
            write_0600(&out.join("settings.json"), "{not json")?;
            b.rejected.push(json!({"row": "settings.json", "reason": "corrupt-settings companion seed; must fail closed to last-good"}));
        }
        Tier::Empty => {
            b.write_doc("provider-connections.json", &json!([]))?;
            b.write_doc("combos.json", &json!([]))?;
            b.write_doc("api-keys.json", &json!([]))?;
            b.write_doc("dashboard-auth.json", &dashboard_auth(seed, b.epoch_ms))?;
            build_history(&mut b, &c)?;
        }
        Tier::Realistic | Tier::Gate => {
            let accounts = build_accounts(&mut b, &c)?;
            b.write_doc("provider-connections.json", &Value::Array(accounts))?;
            let keys = build_keys(&mut b, &c)?;
            b.write_doc("api-keys.json", &Value::Array(keys))?;
            let combos = build_combos(&mut b, &c)?;
            b.write_doc("combos.json", &Value::Array(combos))?;
            let proxies = build_proxies(&mut b, &c);
            b.write_doc("proxies.json", &proxies)?;
            let aliases: Map<String, Value> = (0..c.aliases)
                .map(|i| {
                    (
                        format!("alias-{i}"),
                        json!(format!(
                            "{}/model-{:05}",
                            provider_id(i % PROVIDERS),
                            i % c.models
                        )),
                    )
                })
                .collect();
            b.write_doc("model-aliases.json", &Value::Object(aliases))?;
            let prefixes: Map<String, Value> = (0..c.prefixes)
                .map(|i| (provider_id(i), json!(format!("fxp{i:02}"))))
                .collect();
            b.write_doc("provider-prefixes.json", &Value::Object(prefixes))?;
            let mut settings = Settings::default();
            settings.ui.default_combo = Some("fixture-combo-0".into());
            settings.ui.theme = "dark".into();
            b.write_doc(
                "settings.json",
                &serde_json::to_value(&settings).map_err(|e| e.to_string())?,
            )?;
            b.write_doc("dashboard-auth.json", &dashboard_auth(seed, b.epoch_ms))?;
            // quota records: 1 per account + 1 per key, partial/at/over/zero cap
            let quota_rows: Vec<Value> = (0..c.accounts + c.keys)
                .map(|i| {
                    let cap = [100.0, 100.0, 100.0, 0.0][i % 4];
                    let used = [40.0, 100.0, 140.0, 0.0][i % 4];
                    json!({"id": format!("quota-{i}"), "cap_usd": cap, "used_usd": used, "window": "monthly"})
                })
                .collect();
            b.write_doc("quotas.json", &Value::Array(quota_rows))?;
            build_history(&mut b, &c)?;
        }
    }
    assert_floors(&b, &c)?;

    let tier_name = match tier {
        Tier::Realistic => "realistic",
        Tier::Gate => "gate",
        Tier::Empty => "empty",
        Tier::Corrupt => "corrupt",
        Tier::Malformed => "malformed",
        Tier::CorruptSettings => "corrupt-settings",
    };
    let manifest = json!({
        "tier": tier_name,
        "seed": seed,
        "epoch_ms": b.epoch_ms,
        "builder": "examples/fixture_builder.rs",
        "route": "offline",
        "history_construction": "production schema via HistoryWriter::start, bulk insert discovered columns",
        "counts": {
            "accounts": c.accounts, "models": c.models, "combos": c.combos,
            "history": c.history, "keys": c.keys, "proxies": c.proxies,
            "aliases": c.aliases, "prefixes": c.prefixes, "audit": c.audit,
            "quota_records": c.accounts + c.keys,
        },
        "categories": b.categories,
        "canaries": b.canaries,
        "rejected": b.rejected,
        "fixture_password": FIXTURE_PASSWORD,
        "mock_endpoint_map": {"base_urls": "https://<provider>.fixture.test/v1 or http://127.0.0.1:9/v1 (allow_internal rows)"},
        "volatile_fields": ["seed_time_ms", "history.db file bytes (WAL/page layout)"],
        "seed_time_ms": started.elapsed().as_millis(),
    });
    b.write_doc("fixture-manifest.json", &manifest)?;
    Ok(manifest)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut tier = Tier::Realistic;
    let mut seed: u64 = 20261225;
    let mut out: Option<PathBuf> = None;
    let mut wipe = false;
    let mut epoch_ms: Option<u128> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tier" => {
                i += 1;
                tier = match args.get(i).map(|s| s.as_str()) {
                    Some("realistic") => Tier::Realistic,
                    Some("gate") => Tier::Gate,
                    Some("empty") => Tier::Empty,
                    Some("corrupt") => Tier::Corrupt,
                    Some("malformed") => Tier::Malformed,
                    Some("corrupt-settings") => Tier::CorruptSettings,
                    other => {
                        eprintln!("unknown tier {other:?}");
                        std::process::exit(2);
                    }
                };
            }
            "--seed" => {
                i += 1;
                seed = args.get(i).and_then(|s| s.parse().ok()).unwrap_or_else(|| {
                    eprintln!("--seed needs an integer");
                    std::process::exit(2);
                });
            }
            "--out" => {
                i += 1;
                out = args.get(i).map(PathBuf::from);
            }
            "--wipe" => wipe = true,
            "--epoch-ms" => {
                i += 1;
                epoch_ms = Some(args.get(i).and_then(|s| s.parse().ok()).unwrap_or_else(|| {
                    eprintln!("--epoch-ms needs an integer");
                    std::process::exit(2);
                }));
            }
            other => {
                eprintln!("unknown arg {other}; usage: fixture_builder --tier realistic|gate|empty|corrupt|malformed|corrupt-settings --seed N --out DIR [--wipe] [--epoch-ms N]");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let Some(out) = out else {
        eprintln!("--out DIR is required");
        std::process::exit(2);
    };
    match match epoch_ms {
        Some(epoch) => run_at(tier, seed, &out, wipe, epoch),
        None => run(tier, seed, &out, wipe),
    } {
        Ok(manifest) => {
            println!(
                "fixture ready: tier={} seed={} accounts={} history={} canaries={} out={}",
                manifest["tier"],
                seed,
                manifest["counts"]["accounts"],
                manifest["counts"]["history"],
                manifest["canaries"]
                    .as_array()
                    .map(|a| a.len())
                    .unwrap_or(0),
                out.display()
            );
        }
        Err(e) => {
            eprintln!("fixture builder failed: {e}");
            std::process::exit(1);
        }
    }
}
