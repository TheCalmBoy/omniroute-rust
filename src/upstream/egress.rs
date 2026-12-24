//! Egress plumbing: how an upstream request leaves this host.
//!
//! Two layers live here. The descriptive one parses, classifies and masks
//! proxy URLs, and nothing in it dials a socket. The pool layer ([`ProxyPool`])
//! turns a *set* of proxy entries plus a per-scope rotation strategy into a
//! concrete exit for one request (parity with upstream OmniRoute's
//! `proxy_registry` / `proxy_assignments` / `proxy_scope_rotation` tables).
//!
//! The vocabulary is:
//! * [`Egress`] — the resolved exit for one connection (`direct`, `http_connect`,
//!   `socks5`, `socks5h`).
//! * [`ProxyPool`] — the pool: entries, health, per-(provider, connection)
//!   rotation cursors and the five strategies.
//! * [`RotationStrategy`] — `round-robin | random | sticky | latency | session`.
//! * [`validate_proxy_url`] — accept/reject a proxy URL before it is stored.
//! * [`mask_proxy_url`] / [`mask_egress_label`] — display forms that never leak
//!   the userinfo, since a proxy URL carries `user:pass`.
//!
//! Fail-closed rule (upstream `opencodeRequiredProxy.ts`): a connection that
//! declares a required proxy, or is pinned to a pool, never falls back to a
//! direct dial from the real IP. See [`ProxyPool::resolve`].

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;
use reqwest::Client;

/// How a request leaves this host.
///
/// A proxy is not just a network hop: the exit IP is an accounting and policy
/// dimension, so the resolved egress is a first-class value rather than a raw
/// string. `Debug` is implemented by hand because the raw URL may carry
/// `user:pass` and must never reach a log line.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum Egress {
    /// Dial the upstream host directly from this host's own address.
    #[default]
    Direct,
    /// Tunnel through an HTTP CONNECT proxy (`http://user:pass@host:port`).
    HttpConnect { url: String },
    /// Tunnel through a SOCKS5 proxy with local name resolution
    /// (`socks5://user:pass@host:port`, curl convention: the gateway
    /// resolves the target hostname, the proxy dials an IP).
    Socks5 { url: String },
    /// Tunnel through a SOCKS5 proxy that resolves the target hostname
    /// itself (`socks5h://...`, curl convention: hostname goes to the
    /// proxy, no local DNS lookup leaks the target name).
    Socks5h { url: String },
}

impl std::fmt::Debug for Egress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Direct => formatter.write_str("Egress::Direct"),
            Self::HttpConnect { url } => {
                write!(formatter, "Egress::HttpConnect({})", mask_proxy_url(url))
            }
            Self::Socks5 { url } => write!(formatter, "Egress::Socks5({})", mask_proxy_url(url)),
            Self::Socks5h { url } => write!(formatter, "Egress::Socks5h({})", mask_proxy_url(url)),
        }
    }
}

/// Operator-facing display form: the masked label, never the userinfo.
///
/// A connection's `proxy_url` may carry `user:pass`, so `{egress}` in a log line
/// must render the same redaction [`Egress::masked_label`] applies — not the raw
/// URL.
impl std::fmt::Display for Egress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.masked_label())
    }
}

impl Egress {
    /// Resolve a connection's optional `proxy_url` into an egress.
    ///
    /// The URL scheme selects the tunnel: `http`/`https` → HTTP CONNECT,
    /// `socks5` → local resolution, `socks5h` → proxy-side resolution. An
    /// unsupported scheme is kept in the HTTP variant so the dial reports it
    /// loudly instead of silently using the direct egress.
    pub fn from_proxy_url(proxy_url: Option<&str>) -> Self {
        let Some(url) = proxy_url.map(str::trim).filter(|url| !url.is_empty()) else {
            return Self::Direct;
        };
        let scheme = reqwest::Url::parse(url)
            .ok()
            .map(|parsed| parsed.scheme().to_ascii_lowercase());
        match scheme.as_deref() {
            Some("socks5") => Self::Socks5 { url: url.to_string() },
            Some("socks5h") => Self::Socks5h { url: url.to_string() },
            _ => Self::HttpConnect { url: url.to_string() },
        }
    }

    pub fn is_direct(&self) -> bool {
        matches!(self, Self::Direct)
    }

    /// The [`Egress`] that dials through a pool entry.
    ///
    /// A [`ProxyKind::CfWorker`] entry is not a tunnel — its dispatch rewrites
    /// the URL instead — so it has no `Egress` variant and maps to
    /// [`Egress::Direct`] here. That is only correct on the
    /// `rewrite_to_worker` branch, where the worker origin replaces the
    /// target; a caller that dials this egress without rewriting would
    /// bypass the relay.
    pub fn from_entry(entry: &ProxyEntry) -> Self {
        match entry.kind {
            ProxyKind::CfWorker => Self::Direct,
            ProxyKind::Http => Self::HttpConnect { url: entry.url.clone() },
            ProxyKind::Socks5 => match ProxyUrl::parse(&entry.url) {
                Ok(proxy) if proxy.scheme == ProxyScheme::Socks5h => {
                    Self::Socks5h { url: entry.url.clone() }
                }
                _ => Self::Socks5 { url: entry.url.clone() },
            },
        }
    }

    /// Transport mode, stable for logs and the status endpoint.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::HttpConnect { .. } => "http_connect",
            Self::Socks5 { .. } => "socks5",
            Self::Socks5h { .. } => "socks5h",
        }
    }

    /// Accounting identity of this egress: `scheme://host:port` with the
    /// userinfo stripped, or `None` for a direct dial (which keeps the
    /// pre-proxy bucket keys unchanged). This string is a bucket key, so it
    /// must be stable and secret-free.
    pub fn label(&self) -> Option<String> {
        match self {
            Self::Direct => None,
            Self::HttpConnect { url } | Self::Socks5 { url } | Self::Socks5h { url } => {
                Some(ProxyUrl::parse(url).map_or_else(
                    |_| "invalid://proxy".to_string(),
                    |proxy| format!("{}://{}", proxy.scheme.as_str(), proxy.authority()),
                ))
            }
        }
    }

    /// Operator-facing label: mode, masked host and port, never the userinfo.
    pub fn masked_label(&self) -> String {
        match self {
            Self::Direct => "direct".to_string(),
            Self::HttpConnect { url } | Self::Socks5 { url } | Self::Socks5h { url } => {
                mask_proxy_url(url)
            }
        }
    }
}

/// Redact the credentials of a proxy URL and mask most of its host, keeping
/// enough of it to tell two exits apart in a log or the status endpoint.
pub fn mask_proxy_url(url: &str) -> String {
    let Ok(proxy) = ProxyUrl::parse(url) else {
        // Never echo the raw string: an unparsable proxy URL may still contain
        // the password the operator typed.
        return "<unparsable-proxy>".to_string();
    };
    format!("{}://{}", proxy.scheme.as_str(), mask_authority(&proxy.authority()))
}

/// Mask an `egress_label` produced by [`Egress::label`] for display.
pub fn mask_egress_label(label: &str) -> String {
    match label.split_once("://") {
        Some((scheme, authority)) => format!("{scheme}://{}", mask_authority(authority)),
        None => mask_authority(label),
    }
}

/// Mask the host part of a `host:port` authority. IPv4 keeps its first two
/// octets, an IPv6 literal keeps its first segment, a hostname keeps its
/// first character and its domain suffix.
fn mask_authority(authority: &str) -> String {
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') || host.starts_with('[') => (host, Some(port)),
        _ => (authority, None),
    };
    let masked = if let Ok(address) = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
        match address {
            IpAddr::V4(v4) => {
                let octets = v4.octets();
                format!("{}.{}.*.*", octets[0], octets[1])
            }
            IpAddr::V6(v6) => {
                // One segment only: three segments plus the port
                // identified the exit's /48 and service.
                format!("{:x}:…", v6.segments()[0])
            }
        }
    } else if let Some((first, suffix)) = host.split_once('.') {
        let initial: String = first.chars().take(1).collect();
        format!("{initial}***.{suffix}")
    } else {
        let prefix: String = host.chars().take(3).collect();
        format!("{prefix}***")
    };
    match port {
        Some(port) => format!("{masked}:{port}"),
        None => masked,
    }
}

/// Classify a proxy URL (or worker origin) into a [`ProxyKind`].
///
/// `http`/`https` are CONNECT tunnels, `socks5`/`socks5h` are SOCKS5 tunnels,
/// and a `cfworker://` URL names a Cloudflare-Worker relay (its authority is the
/// worker's own origin). Anything else is not a usable exit — `None` so the
/// caller fails closed instead of guessing.
pub fn classify_kind(url: &str) -> Option<ProxyKind> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    match parsed.scheme() {
        "http" | "https" => Some(ProxyKind::Http),
        "socks5" | "socks5h" => Some(ProxyKind::Socks5),
        "cfworker" => Some(ProxyKind::CfWorker),
        _ => None,
    }
}

/// Does this string look like a *masked* proxy URL — the display form a
/// `GET` returns (`http://192.0.*.*:3128`, `http://p***.example:3128`,
/// `http://user:****@host`, `<unparsable-proxy>`) — rather than a dialable
/// one? A masked value written back into a stored `proxy_url` silently
/// destroys the real credentials/host, so every write path refuses it
/// fail-closed instead of storing an exit that can never dial.
pub fn proxy_url_looks_masked(url: &str) -> bool {
    let raw = url.trim();
    if raw.starts_with('<') {
        return true;
    }
    let authority = raw
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(raw)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    authority.contains("**")
        || authority.contains(".*")
        || authority.contains("*.")
        || authority.contains('•')
        || authority.contains('…')
}

/// Validate a proxy URL before it is accepted into a connection's config.
pub fn validate_proxy_url(url: &str) -> Result<(), String> {
    if proxy_url_looks_masked(url) {
        return Err(
            "proxy URL looks masked (a display value such as http://user:****@host); \
             send the real URL, or distribute a stored proxy by id"
                .to_string(),
        );
    }
    ProxyUrl::parse(url).map(|_| ())
}

/// Error code reported when a downstream dispatch never reached the upstream
/// because its egress (proxy tunnel) failed. It is retryable through another
/// exit and says nothing about the credential or the model, so it must stay
/// distinguishable from a bad gateway.
pub const EGRESS_ERROR_CODE: &str = "free_lane_egress";

/// Error code reported when a *required* egress is unavailable and the request
/// is refused rather than silently sent direct (parity:
/// `opencodeRequiredProxy.ts` → `{code:'proxy_unavailable'}`).
pub const PROXY_UNAVAILABLE_CODE: &str = "proxy_unavailable";

/// Default sticky window, matching upstream `proxy_scope_rotation`
/// (`stickyWindowMinutes ?? 30`): long enough to keep provider prompt-cache
/// hits across one working session, short enough to spread load within an hour.
pub const DEFAULT_STICKY_WINDOW_MINUTES: u64 = 30;

/// How many consecutive errors mark an entry [`Health::Failing`], and how long
/// that verdict is trusted before the entry is probed again.
pub const FAILING_AFTER_ERRORS: u32 = 3;
pub const FAILING_COOLDOWN_MS: u64 = 60_000;

/// Rotation strategy for a scope's pool (parity: `ProxyRotationStrategy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationStrategy {
    /// Monotonic persisted cursor; never random. The default.
    RoundRobin,
    /// Uniform pick over the healthy members.
    Random,
    /// Hold one member for a window (default 30 min) to preserve prompt-cache
    /// hits, then advance.
    Sticky,
    /// Lowest rolling-average latency among healthy members.
    Latency,
    /// Pin one conversation (correlation id) to one member via rendezvous hash.
    Session,
}

impl Default for RotationStrategy {
    fn default() -> Self {
        Self::RoundRobin
    }
}

impl RotationStrategy {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "round-robin" | "round_robin" | "roundrobin" | "rr" => Some(Self::RoundRobin),
            "random" => Some(Self::Random),
            "sticky" => Some(Self::Sticky),
            "latency" => Some(Self::Latency),
            "session" => Some(Self::Session),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RoundRobin => "round-robin",
            Self::Random => "random",
            Self::Sticky => "sticky",
            Self::Latency => "latency",
            Self::Session => "session",
        }
    }
}

impl std::fmt::Display for RotationStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Proxy endpoint kind. `CfWorker` is *not* a CONNECT tunnel: it is an HTTP
/// relay that receives the real target in a header, so it takes a separate
/// request-rewrite path behind the same [`ProxyEntry`] (see [`Egress::from_entry`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    /// HTTP CONNECT tunnel (`http://` / `https://`).
    Http,
    /// SOCKS5 tunnel (`socks5://` / `socks5h://`).
    Socks5,
    /// Cloudflare-Worker relay: `base_url` is rewritten to the worker and the
    /// real upstream host rides in [`CF_WORKER_TARGET_HEADER`].
    CfWorker,
}

/// Header carrying the real upstream origin on the CfWorker relay path.
pub const CF_WORKER_TARGET_HEADER: &str = "x-omniroute-target";

impl ProxyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Socks5 => "socks5",
            Self::CfWorker => "cf_worker",
        }
    }
}

/// Health verdict for one pool entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// No signal yet.
    Unknown,
    /// Last dispatch succeeded.
    Ok,
    /// `FAILING_AFTER_ERRORS` consecutive failures; skipped while a healthy
    /// sibling exists, retried once its cooldown lapses.
    Failing { count: u32 },
}

impl Health {
    pub fn is_failing(self) -> bool {
        matches!(self, Self::Failing { .. })
    }
}

/// One member of the pool (parity: a `proxy_registry` row).
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyEntry {
    /// Stable id (`proxy-…`). Survives pool reordering, so the `session`
    /// strategy never remaps a conversation after an operator reorders.
    pub id: String,
    pub kind: ProxyKind,
    /// Tunnel URL for `Http`/`Socks5` (`http://user:pass@host:port`,
    /// `socks5://…`), or the worker origin for `CfWorker`
    /// (`https://my-worker.workers.dev`). The userinfo is secret: `Debug` and
    /// every display form mask it.
    pub url: String,
    /// Operator-facing, already non-secret label.
    pub label: String,
    pub enabled: bool,
    pub health: Health,
    /// Consecutive failures since the last success (drives `Health::Failing`).
    pub consecutive_errors: u32,
    /// Rolling-average latency (ms) of the last sends; `None` until measured.
    pub latency_ms: Option<u64>,
    /// When this entry last served a request (epoch ms; 0 = never).
    pub last_used_ms: u64,
}

impl std::fmt::Debug for ProxyEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyEntry")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("url", &mask_proxy_url(&self.url))
            .field("label", &self.label)
            .field("enabled", &self.enabled)
            .field("health", &self.health)
            .finish_non_exhaustive()
    }
}

impl ProxyEntry {
    /// Masked display form of this entry's URL.
    pub fn masked_label(&self) -> String {
        if !self.label.is_empty() {
            return self.label.clone();
        }
        mask_proxy_url(&self.url)
    }

    /// Bucket key for the per-egress throttle: the tunnel authority, or the
    /// worker origin. Never carries userinfo.
    pub fn egress_key(&self) -> String {
        // Never fall back to the raw URL: an unparsable entry may still
        // carry `user:pass`, and this key reaches throttle buckets and logs.
        ProxyUrl::parse(&self.url).map_or_else(
            |_| "invalid://proxy".to_string(),
            |proxy| format!("{}://{}", proxy.scheme.as_str(), proxy.authority()),
        )
    }

    /// True when this entry may be tried now: enabled, and either not failing
    /// or past its failing cooldown.
    fn eligible(&self, now_ms: u64) -> bool {
        if !self.enabled {
            return false;
        }
        match self.health {
            Health::Unknown | Health::Ok => true,
            Health::Failing { .. } => now_ms.saturating_sub(self.last_used_ms) >= FAILING_COOLDOWN_MS,
        }
    }
}

/// A resolved exit for one dispatch, produced by [`ProxyPool::resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEgress {
    pub entry: ProxyEntry,
    /// True when the caller must rewrite `base_url` to the worker and add the
    /// target header (the CfWorker path), rather than tunnel.
    pub rewrite_to_worker: bool,
}

impl ResolvedEgress {
    pub fn to_egress(&self) -> Egress {
        Egress::from_entry(&self.entry)
    }

    /// Bucket key for the per-egress throttle.
    pub fn throttle_key(&self) -> String {
        self.entry.egress_key()
    }
}

/// Per-scope rotation state (parity: one `proxy_scope_rotation` row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeRotation {
    pub strategy: RotationStrategy,
    /// Monotonic cursor. Only ever incremented; never random.
    pub cursor: u64,
    pub sticky_window_minutes: u64,
    /// Epoch ms the sticky hold started. Meaningful only when `sticky_armed`
    /// is true — `0` is a real timestamp, so it cannot double as "not held".
    pub sticky_since_ms: u64,
    /// True once a sticky hold has been started for this scope.
    pub sticky_armed: bool,
}

impl Default for ScopeRotation {
    fn default() -> Self {
        Self {
            strategy: RotationStrategy::default(),
            cursor: 0,
            sticky_window_minutes: DEFAULT_STICKY_WINDOW_MINUTES,
            sticky_since_ms: 0,
            sticky_armed: false,
        }
    }
}

/// The pool: entries plus per-scope rotation state and per-entry clients.
///
/// `clients` is the "one reqwest `Client` per proxy entry" cache. reqwest has
/// **no** per-request proxy: the proxy is baked into the `Client` at build
/// time, so a per-request client would rebuild a connection pool (and re-do
/// TLS + DNS) on every dispatch. Clients are built lazily on first use and
/// reused for the life of the pool.
/// Caps so adopted pins and cached clients cannot grow without bound.
const MAX_PINS: usize = 256;
const MAX_CLIENTS: usize = 256;

pub struct ProxyPool {
    entries: Vec<ProxyEntry>,
    /// Account pins adopted from `proxy_url`. Kept **separate** from the
    /// roster: a pin belongs to one connection and must never become a
    /// candidate for unrelated scopes through the general pool.
    pins: Vec<ProxyEntry>,
    pin_seq: u64,
    /// Entries registered for each `(provider, connection)` scope. An entry can
    /// serve several scopes, so this is a scope -> ids map (the pool is a
    /// per-scope view over the shared roster, not a partition of it).
    membership: HashMap<String, Vec<String>>,
    rotations: HashMap<String, ScopeRotation>,
    clients: HashMap<String, Client>,
    connect_timeout_ms: u64,
    request_timeout_ms: u64,
}

/// Per-egress throttle bucket (parity: upstream's egress-keyed limiter).
#[derive(Debug, Clone, Copy)]
pub struct EgressThrottle {
    /// Requests admitted per 60s window, per egress bucket.
    rpm: u32,
    /// Minimum spacing between two admissions through one egress.
    min_interval_ms: u64,
}

impl Default for EgressThrottle {
    fn default() -> Self {
        Self { rpm: 60, min_interval_ms: crate::config::DEFAULT_RATE_MIN_INTERVAL_MS }
    }
}

/// Rolling 60s RPM window for one egress bucket.
#[derive(Default)]
struct EgressWindow {
    hits: std::collections::VecDeque<u64>,
}

/// Per-egress rate limiter for free lanes.
///
/// Identity is the exit IP (the bucket key), not the credential: two
/// credentials sharing one egress share its quota (parity:
/// `opencodeEgressThrottle.ts`).
#[derive(Default)]
pub struct EgressThrottles {
    windows: std::collections::HashMap<String, EgressWindow>,
    limits: EgressThrottle,
}

/// Cap on distinct egress buckets kept at once, so churning account pins
/// cannot grow the throttle map without bound.
const MAX_THROTTLE_BUCKETS: usize = 1024;

impl EgressThrottles {
    pub fn new(rpm: u32, min_interval_ms: u64) -> Self {
        Self { windows: HashMap::new(), limits: EgressThrottle { rpm, min_interval_ms } }
    }

    pub fn set_limits(&mut self, rpm: u64, min_interval_ms: u64) {
        self.limits = EgressThrottle {
            rpm: rpm.min(u64::from(u32::MAX)) as u32,
            min_interval_ms,
        };
    }

    fn bucket(&mut self, egress_key: &str, now_ms: u64) -> &mut EgressWindow {
        if !self.windows.contains_key(egress_key)
            && self.windows.len() >= MAX_THROTTLE_BUCKETS
        {
            // Drop buckets whose window has fully aged out; only a map full
            // of live buckets (pathological pin churn) resets wholesale.
            self.windows.retain(|_, window| {
                window
                    .hits
                    .back()
                    .is_some_and(|last| now_ms.saturating_sub(*last) < 60_000)
            });
            if self.windows.len() >= MAX_THROTTLE_BUCKETS {
                self.windows.clear();
            }
        }
        self.windows.entry(egress_key.to_string()).or_default()
    }

    /// Milliseconds until this egress bucket admits the next request.
    pub fn next_slot_ms(&mut self, egress_key: &str, now_ms: u64) -> u64 {
        let limits = self.limits;
        let bucket = self.bucket(egress_key, now_ms);
        // Prune hits older than 60s.
        while let Some(front) = bucket.hits.front().copied() {
            if now_ms.saturating_sub(front) >= 60_000 {
                bucket.hits.pop_front();
            } else {
                break;
            }
        }
        if bucket.hits.len() >= limits.rpm as usize {
            let oldest = bucket.hits.front().copied().unwrap_or(now_ms);
            let release = 60_000u64.saturating_sub(now_ms.saturating_sub(oldest));
            return release;
        }
        if let Some(last) = bucket.hits.back().copied() {
            let since = now_ms.saturating_sub(last);
            if since < limits.min_interval_ms {
                return limits.min_interval_ms - since;
            }
        }
        0
    }

    /// Record a hit against this egress bucket.
    pub fn record(&mut self, egress_key: &str, now_ms: u64) {
        self.bucket(egress_key, now_ms).hits.push_back(now_ms);
    }

    /// True when this egress is below its RPM budget and past the minimum
    /// interval (use when the caller wants a boolean check).
    pub fn allow(&mut self, egress_key: &str, now_ms: u64) -> bool {
        self.next_slot_ms(egress_key, now_ms) == 0
    }
}

// `Client` is `Clone` and shares its connection pool, so cloning the whole
// struct would silently duplicate live caches. The pool is handed around
// behind `Arc` instead.
impl std::fmt::Debug for ProxyPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyPool")
            .field("entries", &self.entries.len())
            .field("rotations", &self.rotations.len())
            .field("clients", &self.clients.len())
            .finish_non_exhaustive()
    }
}

/// Key for a scope's rotation row: `(provider, connection_id)`. An empty
/// connection id means "the provider's ambient pool".
fn scope_key(provider: &str, connection_id: &str) -> String {
    format!("{provider}\u{0}{connection_id}")
}

impl ProxyPool {
    pub fn new(connect_timeout_ms: u64, request_timeout_ms: u64) -> Self {
        Self {
            entries: Vec::new(),
            pins: Vec::new(),
            pin_seq: 0,
            membership: HashMap::new(),
            rotations: HashMap::new(),
            clients: HashMap::new(),
            connect_timeout_ms,
            request_timeout_ms,
        }
    }

    /// Every entry/pin URL (secret-redaction seeding: userinfo in
    /// these URLs is credential material).
    pub fn entry_urls(&self) -> Vec<String> {
        self.entries
            .iter()
            .chain(self.pins.iter())
            .map(|e| e.url.clone())
            .collect()
    }

    /// Replace the pool roster (parity: `proxy_assignments` for a scope,
    /// ordered by `position`). Rotation cursors are preserved so a roster
    /// edit does not reset the deterministic sequence.
    pub fn set_entries(&mut self, entries: Vec<ProxyEntry>) {
        self.entries = entries;
        // A whole-roster replacement is the "global pool" shape: every scope
        // sees the same members, until a scope is given its own assignment.
        self.membership.clear();
        // Drop cached clients for entries that left the pool.
        let live: std::collections::HashSet<&str> = self
            .entries
            .iter()
            .chain(self.pins.iter())
            .map(|e| e.id.as_str())
            .collect();
        self.clients.retain(|id, _| live.contains(id.as_str()));
    }

    /// Entries eligible for one scope, in position order.
    ///
    /// A scope with an explicit assignment uses it; otherwise it sees the whole
    /// roster (the global-pool default). Returns `None` when the scope has
    /// neither an assignment nor any roster — the signal for "ambient/direct".
    fn members_of(&self, key: &str) -> Option<Vec<&ProxyEntry>> {
        if let Some(ids) = self.membership.get(key) {
            let members: Vec<&ProxyEntry> = self
                .entries
                .iter()
                .filter(|e| ids.contains(&e.id))
                .collect();
            return Some(members);
        }
        if self.entries.is_empty() {
            None
        } else {
            Some(self.entries.iter().collect())
        }
    }

    /// Adopt new connect/request timeouts (settings edit). Cached clients
    /// bake the old values in, so they are dropped and rebuilt lazily.
    pub fn set_timeouts(&mut self, connect_timeout_ms: u64, request_timeout_ms: u64) {
        if self.connect_timeout_ms != connect_timeout_ms
            || self.request_timeout_ms != request_timeout_ms
        {
            self.connect_timeout_ms = connect_timeout_ms;
            self.request_timeout_ms = request_timeout_ms;
            self.clients.clear();
        }
    }

    pub fn clear_runtime(&mut self) {
        self.entries.clear();
        self.pins.clear();
        self.membership.clear();
        self.rotations.clear();
        self.clients.clear();
    }

    pub fn entries(&self) -> &[ProxyEntry] {
        &self.entries
    }

    /// Number of cached per-entry clients (the "built lazily, never per
    /// request" invariant, observable for tests and the status page).
    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    pub fn entry(&self, id: &str) -> Option<&ProxyEntry> {
        self.entries
            .iter()
            .chain(self.pins.iter())
            .find(|e| e.id == id)
    }

    fn entry_mut(&mut self, id: &str) -> Option<&mut ProxyEntry> {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            return Some(entry);
        }
        self.pins.iter_mut().find(|e| e.id == id)
    }

    /// Adopt an account's raw `proxy_url` as a pinned pool entry, returning the
    /// entry id the caller must pass to [`ProxyPool::resolve`].
    ///
    /// The legacy `proxy_url` field predates the pool, so the pin arrives as a
    /// URL rather than an id. The entry is registered under a stable derived id
    /// (`required:<url>`) and is idempotent: re-adopting the same URL reuses the
    /// cached entry and its client.
    pub fn adopt_required_url(&mut self, connection_id: &str, url: &str) -> Option<String> {
        let kind = classify_kind(url)?;
        // The id must not embed the URL: it surfaces in error messages and
        // the URL may carry credentials.
        let mut hash = 0xcbf29ce484222325u64;
        for byte in connection_id.bytes().chain([0]).chain(url.bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        let id = format!("required:{connection_id}:{hash:016x}");
        self.pin_seq = self.pin_seq.wrapping_add(1);
        let seq = self.pin_seq;
        // One pin per connection: adopting a new URL replaces the old pin
        // (and its cached client) instead of accumulating both.
        let prefix = format!("required:{connection_id}:");
        let stale: Vec<String> = self
            .pins
            .iter()
            .filter(|e| {
                // The remainder must be exactly the 16-hex hash: a plain
                // prefix match would let connection `a` evict the pin of
                // connection `a:b` (`required:a:b:<hash>`).
                e.id != id
                    && e.id.strip_prefix(&prefix).is_some_and(|rest| {
                        rest.len() == 16 && rest.bytes().all(|b| b.is_ascii_hexdigit())
                    })
            })
            .map(|e| e.id.clone())
            .collect();
        for stale_id in stale {
            self.pins.retain(|e| e.id != stale_id);
            self.clients.remove(&stale_id);
        }
        if let Some(entry) = self.pins.iter_mut().find(|e| e.id == id) {
            entry.enabled = true;
            entry.kind = kind;
            entry.url = url.to_string();
            entry.last_used_ms = seq;
        } else {
            self.pins.push(ProxyEntry {
                id: id.clone(),
                kind,
                url: url.to_string(),
                label: String::new(),
                enabled: true,
                health: Health::Unknown,
                consecutive_errors: 0,
                latency_ms: None,
                last_used_ms: seq,
            });
        }
        // Bound pin accumulation: evict least-recently-adopted pins (and
        // their clients) past the cap.
        while self.pins.len() > MAX_PINS {
            let Some(oldest) = self
                .pins
                .iter()
                .min_by_key(|e| e.last_used_ms)
                .map(|e| e.id.clone())
            else {
                break;
            };
            self.pins.retain(|e| e.id != oldest);
            self.clients.remove(&oldest);
        }
        Some(id)
    }

    /// Set (or change) a scope's strategy, creating the row lazily.
    pub fn set_strategy(&mut self, provider: &str, connection_id: &str, strategy: RotationStrategy) {
        let row = self
            .rotations
            .entry(scope_key(provider, connection_id))
            .or_default();
        row.strategy = strategy;
    }

    pub fn strategy_for(&mut self, provider: &str, connection_id: &str) -> RotationStrategy {
        self.rotations
            .entry(scope_key(provider, connection_id))
            .or_default()
            .strategy
    }

    /// The reqwest `Client` pinned to one proxy entry, built lazily and cached.
    ///
    /// The returned handle is a clone: reqwest's `Client` is an `Arc` over a
    /// shared connection pool, so cloning costs a refcount and keeps the pool
    /// cached here while the caller holds the handle across an `await` (a
    /// `MutexGuard` here cannot cross an await point).
    ///
    /// Returns `Err` with a masked diagnostic when the URL is unparsable or the
    /// client cannot be built — the caller must treat that as "this exit is
    /// unavailable", never as "fall back to direct".
    pub fn client_for(&mut self, entry_id: &str) -> Result<Client, String> {
        if !self.clients.contains_key(entry_id) {
            let Some(entry) = self.entry(entry_id) else {
                return Err(format!("proxy {entry_id} is not in the pool"));
            };
            let client = match entry.kind {
                ProxyKind::CfWorker => build_worker_client(entry, self.connect_timeout_ms, self.request_timeout_ms),
                ProxyKind::Http | ProxyKind::Socks5 => build_tunnel_client(entry, self.connect_timeout_ms, self.request_timeout_ms),
            }
            .map_err(|e| format!("proxy {} unavailable: {e}", entry.masked_label()))?;
            self.clients.insert(entry_id.to_string(), client);
            while self.clients.len() > MAX_CLIENTS {
                let oldest = self
                    .clients
                    .keys()
                    .filter(|id| id.as_str() != entry_id)
                    .min_by_key(|id| {
                        self.entry(id).map(|e| e.last_used_ms).unwrap_or(0)
                    })
                    .cloned();
                let Some(oldest) = oldest else { break };
                self.clients.remove(&oldest);
            }
        }
        Ok(self.clients.get(entry_id).expect("just inserted").clone())
    }

    /// Three-tier resolution for one dispatch.
    ///
    /// 1. `required` — the connection declared a proxy it must use. If it is
    ///    not in the pool (or not enabled) the request **fails closed**:
    ///    `Err(ProxyResolution::RequiredUnavailable)`.
    /// 2. pool assignment — the `(provider, connection)` scope's pool, rotated
    ///    by its strategy. Only healthy members are candidates; a `Failing`
    ///    member is skipped while a healthy sibling exists.
    /// 3. ambient/direct — `None` when no pool and no required proxy: the
    ///    caller uses its ordinary direct client.
    ///
    /// An empty-or-all-unhealthy pool is also fail-closed
    /// (`ProxyResolution::PoolExhausted`) — it never degrades to a direct dial
    /// from the real IP.
    pub fn resolve(
        &mut self,
        provider: &str,
        connection_id: &str,
        required: Option<&str>,
        correlation_id: Option<&str>,
        now_ms: u64,
    ) -> Result<Option<ResolvedEgress>, ProxyResolution> {
        // Tier 1: a required proxy is a hard pin. Fail closed when it is gone.
        if let Some(required_id) = required.map(str::trim).filter(|id| !id.is_empty()) {
            let Some(entry) = self.entry(required_id) else {
                return Err(ProxyResolution::RequiredUnavailable(required_id.to_string()));
            };
            if !entry.enabled {
                return Err(ProxyResolution::RequiredUnavailable(required_id.to_string()));
            }
            return Ok(Some(ResolvedEgress {
                entry: entry.clone(),
                rewrite_to_worker: entry.kind == ProxyKind::CfWorker,
            }));
        }

        // Tier 2: the scope's pool. A pool exists when the operator registered
        // members *or* set a strategy for this scope; when neither, this
        // connection is ambient/direct and the caller keeps its ordinary client.
        //
        // Keyed on membership rather than only on a strategy row, so
        // `set_entries` (registering a pool) is enough to put a connection
        // behind it — a pool that silently resolved to direct would be a
        // fail-OPEN hole, the opposite of what this module exists for.
        let key = scope_key(provider, connection_id);
        let has_row = self.rotations.contains_key(&key);
        if self.entries.is_empty() && !has_row {
            return Ok(None);
        }
        if !has_row {
            // A pool roster without a strategy row still rotates: round-robin is
            // the documented default (never random) and is created lazily here.
            self.rotations.insert(key.clone(), ScopeRotation::default());
        }
        let strategy = self.rotations[&key].strategy;
        let sticky_window = self.rotations[&key].sticky_window_minutes;
        let sticky_armed = self.rotations[&key].sticky_armed;
        let sticky_since = self.rotations[&key].sticky_since_ms;

        let member_entries: Vec<ProxyEntry> = self
            .members_of(&key)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.eligible(now_ms))
            .cloned()
            .collect();
        let candidates: Vec<&ProxyEntry> = member_entries.iter().collect();
        if candidates.is_empty() {
            return Err(ProxyResolution::PoolExhausted);
        }

        let picked_index = match strategy {
            RotationStrategy::Latency => pick_by_latency(&candidates),
            RotationStrategy::Random => pick_random(&candidates),
            RotationStrategy::Sticky => {
                let held_valid = sticky_armed
                    && now_ms.saturating_sub(sticky_since) < sticky_window.saturating_mul(60_000);
                if held_valid {
                    // Hold the member the cursor already points at.
                    (self.rotations[&key].cursor as usize) % candidates.len()
                } else {
                    // Arm (or re-arm) a hold. A lapsed hold advances to the next
                    // member; the very first hold serves the member at the cursor.
                    let row = self.rotations.get_mut(&key).expect("checked above");
                    if row.sticky_armed {
                        row.cursor = row.cursor.wrapping_add(1);
                    }
                    row.sticky_since_ms = now_ms;
                    row.sticky_armed = true;
                    (row.cursor as usize) % candidates.len()
                }
            }
            RotationStrategy::Session => match correlation_id.filter(|id| !id.is_empty()) {
                Some(id) => pick_session(&candidates, id),
                // Upstream falls through to round-robin when no session key.
                None => pick_round_robin(&mut self.rotations.get_mut(&key).expect("checked above"), candidates.len()),
            },
            RotationStrategy::RoundRobin => {
                pick_round_robin(&mut self.rotations.get_mut(&key).expect("checked above"), candidates.len())
            }
        };

        let picked: &ProxyEntry = candidates
            .get(picked_index)
            .copied()
            .unwrap_or_else(|| candidates.first().copied().expect("non-empty"));
        let entry = picked.clone();
        let rewrite_to_worker = entry.kind == ProxyKind::CfWorker;
        self.mark_used(&entry.id, now_ms);
        Ok(Some(ResolvedEgress {
            rewrite_to_worker,
            entry,
        }))
    }

    /// Record that an entry served a request.
    pub fn mark_used(&mut self, entry_id: &str, now_ms: u64) {
        if let Some(entry) = self.entry_mut(entry_id) {
            entry.last_used_ms = now_ms;
        }
    }

    /// Record a successful send: clears the failing streak and folds the
    /// observed latency into the rolling average.
    pub fn record_success(&mut self, entry_id: &str, latency_ms: u64) {
        let Some(entry) = self.entry_mut(entry_id) else {
            return;
        };
        entry.consecutive_errors = 0;
        entry.health = Health::Ok;
        entry.latency_ms = Some(match entry.latency_ms {
            // Exponential moving average, alpha 1/4: recent sends weigh more
            // than history but one fast outlier cannot hide a slow exit.
            Some(prev) => (prev.saturating_mul(3).saturating_add(latency_ms)) / 4,
            None => latency_ms,
        });
    }

    /// Record a failed send. `FAILING_AFTER_ERRORS` consecutive failures mark
    /// the entry `Failing`, so a healthy sibling is preferred next time. Below
    /// that threshold the entry keeps its current verdict: a single error must
    /// not *promote* it to `Ok` (that would launder a real failure), it only
    /// accumulates toward `Failing`.
    pub fn record_failure(&mut self, entry_id: &str) {
        let Some(entry) = self.entry_mut(entry_id) else {
            return;
        };
        entry.consecutive_errors = entry.consecutive_errors.saturating_add(1);
        if entry.consecutive_errors >= FAILING_AFTER_ERRORS {
            entry.health = Health::Failing {
                count: entry.consecutive_errors,
            };
        }
    }

    /// Snapshot for the status endpoint: masked labels + health only.
    pub fn snapshot(&self) -> Vec<(String, ProxyKind, Health, Option<u64>)> {
        self.entries
            .iter()
            .map(|e| (e.masked_label(), e.kind, e.health, e.latency_ms))
            .collect()
    }
}

/// Why [`ProxyPool::resolve`] refused to produce an exit. Every variant is
/// fail-closed: the caller must return `503 EGRESS_ERROR_CODE`, never dispatch
/// direct from the real IP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyResolution {
    /// The connection declared a required proxy that is not in the pool (or is
    /// disabled) — parity: `proxy_unavailable`.
    RequiredUnavailable(String),
    /// A pool is assigned to this scope but no member is healthy now.
    PoolExhausted,
}

impl ProxyResolution {
    /// Operator-safe message (no userinfo, no proxy password).
    pub fn message(&self) -> String {
        match self {
            Self::RequiredUnavailable(id) => format!(
                "required proxy for this connection is unavailable (proxy {id}); refusing to send the request direct"
            ),
            Self::PoolExhausted => {
                "no healthy proxy is available in this connection's egress pool; refusing to send the request direct".to_string()
            }
        }
    }
}

/// Monotonic round-robin: pick at the cursor, then advance past the member
/// actually served so the next pick never re-serves the same head.
fn pick_round_robin(row: &mut ScopeRotation, len: usize) -> usize {
    let idx = (row.cursor as usize) % len;
    row.cursor = row.cursor.wrapping_add(1);
    idx
}

/// Uniform pick over the healthy members.
///
/// This is load-balancing selection, not a secret: the value never keys a
/// credential. `rand` is already a dependency (executor id synthesis) and is
/// unbiased here.
fn pick_random(candidates: &[&ProxyEntry]) -> usize {
    use rand::Rng as _;
    if candidates.is_empty() {
        return 0;
    }
    rand::rng().random_range(0..candidates.len())
}

/// Rendezvous (highest-random-weight) hash of the correlation id over the
/// members. Each member scores `hash(id NUL identity)`; highest wins, ties go
/// to the earlier member. Deterministic for a given (id, roster), so one
/// conversation stays on one exit without any stored state, and reordering the
/// pool never remaps it (identity is the entry id).
fn pick_session(candidates: &[&ProxyEntry], correlation_id: &str) -> usize {
    let mut best_index = 0usize;
    let mut best_score: u64 = 0;
    for (index, entry) in candidates.iter().enumerate() {
        let score = rendezvous_score(correlation_id, &entry.id);
        if index == 0 || score > best_score {
            best_score = score;
            best_index = index;
        }
    }
    best_index
}

/// cyrb53 — a 53-bit non-cryptographic string hash. Even spread over a handful
/// of pool members is all rendezvous needs; the value never leaves the process.
fn rendezvous_score(a: &str, b: &str) -> u64 {
    let mut h1: u64 = 0xdead_beef;
    let mut h2: u64 = 0x41c6_ce57;
    for byte in a.bytes().chain(std::iter::once(0)).chain(b.bytes()) {
        h1 = (h1 ^ u64::from(byte)).wrapping_mul(26_544_357_561);
        h2 = (h2 ^ u64::from(byte)).wrapping_mul(1_597_334_677);
        h1 = h1.rotate_left(13);
        h2 = h2.rotate_left(16);
    }
    h1 ^ h2
}

/// Lowest rolling-average latency. Untested members sort first (`None` → best)
/// so a fresh exit still gets traffic and gathers data, matching upstream
/// `pickByLatency`.
fn pick_by_latency(candidates: &[&ProxyEntry]) -> usize {
    let mut best_index = 0usize;
    let mut best_latency: Option<u64> = None;
    for (index, entry) in candidates.iter().enumerate() {
        match (entry.latency_ms, best_latency) {
            // First candidate always seeds the best.
            _ if index == 0 => {
                best_index = 0;
                best_latency = entry.latency_ms;
            }
            // A member with no measurement beats any measured one.
            (None, Some(_)) => {
                best_index = index;
                best_latency = None;
            }
            (Some(candidate), Some(current)) if candidate < current => {
                best_index = index;
                best_latency = Some(candidate);
            }
            _ => {}
        }
    }
    best_index
}

/// The URL handed to reqwest for one tunnel: scheme preserved
/// verbatim, so `socks5` resolves locally and `socks5h` at the proxy
/// (curl convention). Mapping both to `socks5h` silently turned
/// local-resolution exits into remote-resolution ones.
fn proxy_dial_url(proxy: &ProxyUrl) -> String {
    format!("{}://{}", proxy.scheme.as_str(), proxy.authority_with_userinfo())
}

/// Build the CONNECT/SOCKS5 `Client` for one tunnel entry.
fn build_tunnel_client(entry: &ProxyEntry, connect_timeout_ms: u64, request_timeout_ms: u64) -> Result<Client, String> {
    if entry.kind == ProxyKind::CfWorker {
        return Err("a cf_worker entry is a relay, not a CONNECT tunnel".to_string());
    }
    let proxy = ProxyUrl::parse(&entry.url)?;
    let mut builder = crate::upstream::executor::with_extra_ca(Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .dns_resolver(crate::server::providers_admin::public_only_dns_resolver())
        .user_agent(crate::upstream::executor::DEFAULT_USER_AGENT)
        .redirect(crate::upstream::executor::same_origin_redirect_policy())
        .pool_max_idle_per_host(crate::upstream::executor::PROXY_POOL_MAX_IDLE_PER_HOST)
        .pool_idle_timeout(crate::upstream::executor::POOL_IDLE_TIMEOUT)
        .connect_timeout(Duration::from_millis(connect_timeout_ms))
        .timeout(Duration::from_millis(request_timeout_ms)));
    builder = match proxy.scheme {
        ProxyScheme::Socks5 | ProxyScheme::Socks5h => builder.proxy(
            reqwest::Proxy::all(proxy_dial_url(&proxy))
                .map_err(|e| format!("bad socks5 proxy: {e}"))?,
        ),
        ProxyScheme::Http | ProxyScheme::Https => builder.proxy(
            reqwest::Proxy::all(format!("{}://{}", proxy.scheme.as_str(), proxy.authority_with_userinfo()))
                .map_err(|e| format!("bad http proxy: {e}"))?,
        ),
    };
    builder.build().map_err(|e| e.to_string())
}

/// Build the `Client` for a CfWorker relay entry.
///
/// A worker is not a CONNECT proxy: the request goes *to the worker origin*
/// with the real upstream host in [`CF_WORKER_TARGET_HEADER`], and the worker
/// forwards it. So no `reqwest::Proxy` is installed — only the base URL is
/// rewritten by the caller (see `rewrite_for_worker`).
fn build_worker_client(entry: &ProxyEntry, connect_timeout_ms: u64, request_timeout_ms: u64) -> Result<Client, String> {
    let parsed = reqwest::Url::parse(entry.url.trim()).map_err(|e| format!("bad worker origin: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("cf worker origin must be http(s), got '{}'", parsed.scheme()));
    }
    if parsed.host_str().filter(|h| !h.is_empty()).is_none() {
        return Err("cf worker origin has no host".to_string());
    }
    crate::upstream::executor::with_extra_ca(
        Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .dns_resolver(crate::server::providers_admin::public_only_dns_resolver())
        .user_agent(crate::upstream::executor::DEFAULT_USER_AGENT)
        .redirect(crate::upstream::executor::same_origin_redirect_policy())
        .pool_max_idle_per_host(crate::upstream::executor::PROXY_POOL_MAX_IDLE_PER_HOST)
        .pool_idle_timeout(crate::upstream::executor::POOL_IDLE_TIMEOUT)
        .connect_timeout(Duration::from_millis(connect_timeout_ms))
            .timeout(Duration::from_millis(request_timeout_ms)),
    )
    .build()
    .map_err(|e| e.to_string())
}

/// Rewrite `url` so it targets the worker relay instead of the real upstream,
/// preserving path and query. Returns the worker URL and the target origin
/// value to send in [`CF_WORKER_TARGET_HEADER`].
///
/// ```text
/// https://api.anthropic.com/v1/messages?beta=true
///   → (https://my-worker.workers.dev/v1/messages?beta=true,
///      https://api.anthropic.com)
/// ```
pub fn rewrite_for_worker(worker_origin: &str, url: &str) -> Result<(String, String), String> {
    let worker = reqwest::Url::parse(worker_origin.trim())
        .map_err(|e| format!("bad worker origin: {e}"))?;
    if !matches!(worker.scheme(), "http" | "https") {
        return Err("cf worker origin must be http(s)".to_string());
    }
    if !worker.username().is_empty() || worker.password().is_some() || worker.fragment().is_some() {
        return Err("cf worker origin must not carry credentials or a fragment".to_string());
    }
    let target = reqwest::Url::parse(url).map_err(|e| format!("bad upstream url: {e}"))?;
    if !matches!(target.scheme(), "http" | "https") {
        return Err("upstream url must be http(s) to relay".to_string());
    }
    let origin = match (target.scheme(), target.port()) {
        ("https", None) => format!("https://{}", target.host_str().unwrap_or_default()),
        ("http", None) => format!("http://{}", target.host_str().unwrap_or_default()),
        (scheme, port) => format!(
            "{scheme}://{}{}",
            target.host_str().unwrap_or_default(),
            port.map(|p| format!(":{p}")).unwrap_or_default()
        ),
    };
    // Splice the upstream's path+query onto the worker origin.
    let mut rewritten = worker;
    rewritten.set_path(target.path());
    rewritten.set_query(target.query());
    Ok((rewritten.to_string(), origin))
}

/// Headers the Cloudflare relay worker reads. This is the reference relay's
/// envelope (`open-sse/utils/proxyFetch.ts` / `proxyDispatcher.ts` in the
/// TypeScript gateway, and the worker script its deploy flow uploads): the
/// request is sent to the relay URL **verbatim**, the real upstream origin
/// rides in `x-relay-target`, the path+query in `x-relay-path`, and the
/// shared secret in `x-relay-auth`. The worker refetches
/// `x-relay-target` + `x-relay-path` after deleting the envelope headers.
/// A path-prefix form (`<relay>/<scheme>/<host>/…`) is *not* understood by
/// that worker — it answers without ever reaching the upstream — so no
/// code here may invent one.
pub const RELAY_AUTH_HEADER: &str = "x-relay-auth";
pub const RELAY_TARGET_HEADER: &str = "x-relay-target";
pub const RELAY_PATH_HEADER: &str = "x-relay-path";

/// Which tier supplied the request's own proxy (parity:
/// `src/lib/db/proxies/rotation.ts:928@v3.8.55` `resolveProxyForConnectionFromRegistry`
/// — account, then the connection's provider, then global).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressSource {
    /// The account's own `proxy_url`.
    Account,
    /// The provider-level assignment.
    Provider,
    /// Only the gateway-wide upstream chain applies.
    Upstream,
    /// Nothing is configured: the ordinary direct dial.
    Direct,
}

impl EgressSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Provider => "provider",
            Self::Upstream => "upstream",
            Self::Direct => "direct",
        }
    }
}

/// One configured hop in an [`EgressPlan`].
///
/// `Debug` is manual because a relay hop carries its token and a tunnel hop its
/// userinfo; neither may reach a log line.
#[derive(Clone, PartialEq, Eq)]
pub enum Hop {
    /// A CONNECT / SOCKS5 tunnel. This is the only hop that becomes a
    /// `reqwest::Proxy`.
    Tunnel {
        egress: Egress,
        masked: String,
        proxy_id: Option<String>,
    },
    /// A Cloudflare relay: the request is addressed to the relay origin
    /// verbatim and the real target rides in the `x-relay-*` headers;
    /// nothing about the socket changes.
    Relay {
        origin: String,
        token: Option<String>,
        masked: String,
        proxy_id: Option<String>,
    },
}

impl std::fmt::Debug for Hop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tunnel { masked, proxy_id, .. } => write!(
                formatter,
                "Hop::Tunnel({masked}, id={})",
                proxy_id.as_deref().unwrap_or("-")
            ),
            Self::Relay {
                masked,
                token,
                proxy_id,
                ..
            } => write!(
                formatter,
                "Hop::Relay({masked}, auth={}, id={})",
                if token.is_some() { "set" } else { "none" },
                proxy_id.as_deref().unwrap_or("-")
            ),
        }
    }
}

impl Hop {
    /// A tunnel hop from a raw account `proxy_url`.
    ///
    /// The account tier stores a URL rather than a store id (that field predates
    /// the store), so it is validated here and fails closed if it does not
    /// parse — a configured proxy never degrades to a direct dial.
    pub fn from_url(url: &str) -> Result<Self, String> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Err("empty proxy URL".to_string());
        }
        validate_proxy_url(trimmed).map_err(|e| format!("proxy_url: {e}"))?;
        let egress = Egress::from_proxy_url(Some(trimmed));
        if egress.is_direct() {
            return Err("proxy_url did not resolve to a tunnel".to_string());
        }
        Ok(Self::Tunnel {
            egress,
            masked: mask_proxy_url(trimmed),
            proxy_id: None,
        })
    }

    /// A hop from a stored registry record. The record's declared kind must
    /// agree with its URL scheme; a hand-edited store that disagrees fails
    /// closed instead of dialling the other transport.
    pub fn from_record(record: &crate::server::proxies_admin::Proxy) -> Result<Self, String> {
        use crate::server::proxies_admin::ProxyKind as Stored;
        let url = record.dial_url()?;
        match record.kind {
            Stored::CfRelay => Ok(Self::Relay {
                origin: url.trim_end_matches('/').to_string(),
                token: record.relay_token.clone(),
                masked: mask_proxy_url(&url),
                proxy_id: Some(record.id.clone()),
            }),
            Stored::Http | Stored::Socks5 => {
                validate_proxy_url(&url).map_err(|e| format!("proxy '{}': {e}", record.id))?;
                let scheme = reqwest::Url::parse(&url)
                    .map_err(|e| format!("proxy '{}': invalid URL: {e}", record.id))?
                    .scheme()
                    .to_ascii_lowercase();
                let matches_kind = match record.kind {
                    Stored::Http => matches!(scheme.as_str(), "http" | "https"),
                    Stored::Socks5 => matches!(scheme.as_str(), "socks5" | "socks5h"),
                    Stored::CfRelay => false,
                };
                if !matches_kind {
                    return Err(format!(
                        "proxy '{}' is stored as {} but its URL scheme is '{scheme}'",
                        record.id,
                        record.kind.as_str()
                    ));
                }
                Ok(Self::Tunnel {
                    egress: Egress::from_proxy_url(Some(&url)),
                    masked: mask_proxy_url(&url),
                    proxy_id: Some(record.id.clone()),
                })
            }
        }
    }

    pub fn is_tunnel(&self) -> bool {
        matches!(self, Self::Tunnel { .. })
    }

    /// The tunnel URL, if this hop is a tunnel.
    pub fn tunnel_url(&self) -> Option<&str> {
        match self {
            Self::Tunnel { egress, .. } => match egress {
                Egress::Direct => None,
                Egress::HttpConnect { url } | Egress::Socks5 { url } | Egress::Socks5h { url } => {
                    Some(url.as_str())
                }
            },
            Self::Relay { .. } => None,
        }
    }

    /// The endpoint this hop dials: tunnel URL or relay origin.
    pub fn dial_url(&self) -> Option<&str> {
        match self {
            Self::Tunnel { .. } => self.tunnel_url(),
            Self::Relay { origin, .. } => Some(origin.as_str()),
        }
    }

    pub fn masked(&self) -> &str {
        match self {
            Self::Tunnel { masked, .. } | Self::Relay { masked, .. } => masked,
        }
    }

    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Tunnel { .. } => "tunnel",
            Self::Relay { .. } => "cf_relay",
        }
    }
}

/// The resolved way out for one request.
///
/// It answers three questions separately, because the transports differ:
/// * [`EgressPlan::proxy_url`] — the one `reqwest::Proxy` to install, if any.
/// * [`EgressPlan::relay_url_for`] — the relay endpoint to address, if a CF
///   relay is configured.
/// * [`EgressPlan::headers_for`] — the `x-relay-*` envelope for one target.
///
/// Splitting them is what makes "upstream chain + second layer" expressible:
/// a proxy and a relay rewrite compose, two proxies do not.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EgressPlan {
    /// Which tier supplied the request's own hop.
    pub source: EgressSource,
    /// The gateway-wide chain hop every request goes through first.
    pub upstream: Option<Hop>,
    /// The account/provider hop that rides on top of the chain.
    pub layer: Option<Hop>,
    /// What this plan had to refuse, stated rather than silently dropped.
    pub notes: Vec<String>,
}

impl Default for EgressSource {
    fn default() -> Self {
        Self::Direct
    }
}

impl EgressPlan {
    pub fn is_direct(&self) -> bool {
        self.upstream.is_none() && self.layer.is_none()
    }

    /// The `reqwest::Proxy` this plan installs. Exactly one hop can be a
    /// tunnel, so the chain hop wins when both are somehow present.
    pub fn proxy_url(&self) -> Option<&str> {
        self.upstream
            .as_ref()
            .and_then(Hop::tunnel_url)
            .or_else(|| self.layer.as_ref().and_then(Hop::tunnel_url))
    }

    /// Every endpoint this plan dials (both hops: a relay origin and
    /// a tunnel can compose, and either may be internal).
    pub fn dial_urls(&self) -> Vec<&str> {
        [self.upstream.as_ref(), self.layer.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(Hop::dial_url)
            .collect()
    }

    /// `(origin, token)` of the relay hop, if any.
    pub fn relay(&self) -> Option<(&str, Option<&str>)> {
        for hop in [self.upstream.as_ref(), self.layer.as_ref()].into_iter().flatten() {
            if let Hop::Relay { origin, token, .. } = hop {
                return Some((origin.as_str(), token.as_deref()));
            }
        }
        None
    }

    /// The URL to address for `target`: the relay endpoint verbatim when a
    /// relay hop applies (the target itself moves into the envelope
    /// headers), else `target` unchanged. Validates both URLs even though
    /// only the relay endpoint is returned, so an unusable target fails
    /// closed here instead of being handed to the worker.
    pub fn relay_url_for(&self, target: &str) -> Result<String, String> {
        match self.relay() {
            Some((origin, _)) => rewrite_for_relay(origin, target),
            None => Ok(target.to_string()),
        }
    }

    /// The `x-relay-*` envelope for one target: origin, path+query, and the
    /// auth token when the relay has one. Empty when no relay applies.
    /// Never contains the tunnel's userinfo or the target's.
    pub fn headers_for(&self, target: &str) -> Result<Vec<(String, String)>, String> {
        match self.relay() {
            Some((_, token)) => relay_headers_for(target, token),
            None => Ok(Vec::new()),
        }
    }

    /// Identity of the exit for logs and the admin view (masked).
    pub fn egress_key(&self) -> String {
        self.upstream
            .as_ref()
            .or(self.layer.as_ref())
            .map(|hop| hop.masked().to_string())
            .unwrap_or_else(|| "direct".to_string())
    }

    /// Bucket key for the per-egress throttle. Unlike [`Self::egress_key`]
    /// this is not masked: two exits that mask to the same label must not
    /// share a bucket. It still never carries userinfo — a tunnel keys on
    /// `scheme://authority`, a relay on its masked origin.
    pub fn throttle_key(&self) -> String {
        match self.upstream.as_ref().or(self.layer.as_ref()) {
            Some(Hop::Tunnel { egress, .. }) => {
                egress.label().unwrap_or_else(|| "direct".to_string())
            }
            Some(Hop::Relay { masked, .. }) => masked.clone(),
            None => "direct".to_string(),
        }
    }

    /// Cache key for the plan's `Client`: only the tunnel URL changes the
    /// client, since the relay is a URL rewrite.
    pub fn client_cache_key(&self) -> String {
        self.proxy_url()
            .map(|url| url.to_string())
            .unwrap_or_else(|| "direct".to_string())
    }

    /// Refuse the combinations one HTTP client cannot express, and record the
    /// ones it can only express approximately.
    pub fn compose(&mut self) -> Result<(), String> {
        let tunnels = [self.upstream.as_ref(), self.layer.as_ref()]
            .into_iter()
            .flatten()
            .filter(|hop| hop.is_tunnel())
            .count();
        let relays = [self.upstream.as_ref(), self.layer.as_ref()]
            .into_iter()
            .flatten()
            .filter(|hop| !hop.is_tunnel())
            .count();
        if tunnels > 1 {
            return Err(
                "cannot chain two tunnels: the HTTP client applies exactly one proxy per request, \
                 so the second-layer tunnel would be silently ignored. Use a Cloudflare relay as \
                 one of the two hops, or clear one of them."
                    .to_string(),
            );
        }
        if relays > 1 {
            return Err(
                "cannot nest two Cloudflare relays: the x-relay-* envelope has a single hop"
                    .to_string(),
            );
        }
        if tunnels == 1 && relays == 1 {
            self.notes.push(
                "the relay envelope and the tunnel compose: the request is addressed to the relay \
                 origin and dialled through the tunnel"
                    .to_string(),
            );
        }
        if let Some(hop) = self.upstream.as_ref() {
            if hop.is_tunnel() && self.layer.is_none() {
                self.notes.push(
                    "the chain is the only hop: a second-layer http/socks5 tunnel on top of it \
                     cannot be expressed by the HTTP client"
                        .to_string(),
                );
            }
        }
        Ok(())
    }

    /// Build the `Client` this plan needs. Fails closed: a configured exit that
    /// cannot be built is an error, never a silent direct dial.
    pub fn build_client(
        &self,
        connect_timeout_ms: u64,
        request_timeout_ms: u64,
    ) -> Result<Client, String> {
        let mut plan = self.clone();
        plan.compose()?;
        let mut builder = crate::upstream::executor::with_extra_ca(Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .dns_resolver(crate::server::providers_admin::public_only_dns_resolver())
            .user_agent(crate::upstream::executor::DEFAULT_USER_AGENT)
            // Same credential rule as every other dispatch client: a plan
            // client carries provider keys and the relay token, so a
            // redirect may only stay on the starting origin. Without this
            // the reqwest default followed cross-origin redirects with
            // `x-api-key` / `x-relay-auth` attached (and could bounce the
            // gateway at an internal address).
            .redirect(crate::upstream::executor::same_origin_redirect_policy())
            .pool_max_idle_per_host(crate::upstream::executor::PROXY_POOL_MAX_IDLE_PER_HOST)
            .pool_idle_timeout(crate::upstream::executor::POOL_IDLE_TIMEOUT)
            .connect_timeout(Duration::from_millis(connect_timeout_ms))
            .timeout(Duration::from_millis(request_timeout_ms)));
        if let Some(url) = plan.proxy_url() {
            // Rebuild the dial URL from the parsed authority, like the
            // pool's tunnel builder: a stored pin may carry a path or
            // percent-encoded userinfo that reqwest's proxy parser would
            // reject or misread. The scheme is preserved verbatim:
            // socks5 resolves locally, socks5h at the proxy (see `Egress`).
            let parsed = ProxyUrl::parse(url)
                .map_err(|e| format!("proxy {} unusable: {e}", mask_proxy_url(url)))?;
            let dial_url = proxy_dial_url(&parsed);
            let proxy = reqwest::Proxy::all(&dial_url).map_err(|error| {
                format!("proxy {} unusable: {error}", mask_proxy_url(url))
            })?;
            builder = builder.proxy(proxy);
        }
        builder.build().map_err(|e| e.to_string())
    }

    /// JSON form for the admin surface and the request log.
    pub fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "source": self.source.as_str(),
            "direct": self.is_direct(),
            "egress_key": self.egress_key(),
            "upstream": self.upstream.as_ref().map(describe_hop),
            "layer": self.layer.as_ref().map(describe_hop),
            "notes": self.notes,
        })
    }

    /// Resolve a plan against a store alone, for callers that hold it directly
    /// (the executor's egress tier) and for tests. [`Egress::resolve`] is the
    /// `AppState` entry point a request builder uses.
    pub fn resolve_parts(
        store: &crate::server::proxies_admin::ProxyStore,
        provider: &str,
        account_proxy_url: Option<&str>,
    ) -> Result<Self, String> {
        Self::resolve_parts_account(store, provider, None, account_proxy_url)
    }

    /// [`Self::resolve_parts`] plus the account tier stored by proxy id
    /// (`account_proxies` in `proxies.json`). Precedence for the layer:
    /// the connection's own `proxy_url` (a hand-set tunnel always wins, so
    /// editing it in the dashboard is never shadowed by a stale pin), then
    /// the account pin — the only way a Cloudflare relay, which has no
    /// tunnel URL, can pin one account — then the provider assignment.
    pub fn resolve_parts_account(
        store: &crate::server::proxies_admin::ProxyStore,
        provider: &str,
        connection_id: Option<&str>,
        account_proxy_url: Option<&str>,
    ) -> Result<Self, String> {
        if !store.proxies_enabled() {
            return Ok(Self::default());
        }
        let mut plan = Self::default();
        match account_proxy_url
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            Some(url) => {
                plan.layer = Some(Hop::from_url(url)?);
                plan.source = EgressSource::Account;
            }
            None => {
                let account_pin = connection_id
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .and_then(|id| store.account_proxy(id).map(|proxy_id| (id, proxy_id)));
                if let Some((connection_id, proxy_id)) = account_pin {
                    let record = store.get(&proxy_id).ok_or_else(|| {
                        format!(
                            "connection '{connection_id}' is assigned proxy '{proxy_id}', which is no \
                             longer in the store"
                        )
                    })?;
                    if !record.enabled {
                        return Err(format!(
                            "connection '{connection_id}' is assigned proxy '{proxy_id}', which is disabled"
                        ));
                    }
                    plan.layer = Some(Hop::from_record(&record)?);
                    plan.source = EgressSource::Account;
                } else if let Some(proxy_id) = store.provider_proxy(provider) {
                    let record = store.get(&proxy_id).ok_or_else(|| {
                        format!(
                            "provider '{provider}' is assigned proxy '{proxy_id}', which is no \
                             longer in the store"
                        )
                    })?;
                    if !record.enabled {
                        return Err(format!(
                            "provider '{provider}' is assigned proxy '{proxy_id}', which is disabled"
                        ));
                    }
                    plan.layer = Some(Hop::from_record(&record)?);
                    plan.source = EgressSource::Provider;
                }
            }
        }
        let chain = store.upstream();
        if chain.enabled {
            let proxy_id = chain
                .proxy_id
                .as_deref()
                .ok_or_else(|| "the upstream chain is enabled but names no proxy".to_string())?;
            let record = store.get(proxy_id).ok_or_else(|| {
                format!(
                    "the upstream chain names proxy '{proxy_id}', which is no longer in the store"
                )
            })?;
            if !record.enabled {
                return Err(format!(
                    "the upstream chain names proxy '{proxy_id}', which is disabled"
                ));
            }
            plan.upstream = Some(Hop::from_record(&record)?);
            if plan.layer.is_none() {
                plan.source = EgressSource::Upstream;
            }
        }
        plan.compose()?;
        Ok(plan)
    }

    /// The plan for probing one stored record: the record is the layer, and the
    /// gateway-wide chain still applies underneath it (unless the record *is*
    /// the chain, in which case it moves into the chain slot).
    pub fn plan_for_record(
        store: &crate::server::proxies_admin::ProxyStore,
        record: &crate::server::proxies_admin::Proxy,
    ) -> Result<Self, String> {
        let mut plan = Self {
            source: EgressSource::Provider,
            upstream: None,
            layer: Some(Hop::from_record(record)?),
            notes: Vec::new(),
        };
        let chain = store.upstream();
        if chain.enabled {
            match chain.proxy_id.as_deref() {
                Some(id) if id == record.id => {
                    plan.upstream = plan.layer.take();
                    plan.source = EgressSource::Upstream;
                }
                Some(id) => {
                    let head = store.get(id).ok_or_else(|| {
                        format!("the upstream chain names proxy '{id}', which is no longer in the store")
                    })?;
                    plan.upstream = Some(Hop::from_record(&head)?);
                }
                None => return Err("the upstream chain is enabled but names no proxy".to_string()),
            }
        }
        plan.compose()?;
        Ok(plan)
    }
}

fn describe_hop(hop: &Hop) -> serde_json::Value {
    match hop {
        Hop::Tunnel { egress, masked, proxy_id } => serde_json::json!({
            "kind": "tunnel",
            "mode": egress.as_str(),
            "masked": masked,
            "proxy_id": proxy_id,
        }),
        Hop::Relay { masked, token, proxy_id, .. } => serde_json::json!({
            "kind": "cf_relay",
            "masked": masked,
            "proxy_id": proxy_id,
            "relay_auth": token.is_some(),
        }),
    }
}

/// Validate a relay endpoint and the target it would carry, returning the
/// endpoint to address verbatim.
///
/// The worker contract is a header envelope, not a URL rewrite: the
/// request goes to the relay URL exactly as configured (path prefix and
/// all) and [`relay_headers_for`] names the real target. Returning
/// anything derived from `url` here — a `<relay>/<scheme>/<host>/…`
/// splice — produces a request the deployed worker cannot route.
pub fn rewrite_for_relay(origin: &str, url: &str) -> Result<String, String> {
    let origin = origin.trim().trim_end_matches('/');
    if origin.is_empty() {
        return Err("relay origin is empty".to_string());
    }
    // The endpoint is addressed as-is, so a hand-edited store entry
    // carrying userinfo, a query or a fragment would smuggle a second
    // meaning past the dial (a fragment swallows the path). Validate it
    // as a URL, not just a prefix.
    let parsed_origin =
        reqwest::Url::parse(origin).map_err(|e| format!("bad relay origin: {e}"))?;
    if !matches!(parsed_origin.scheme(), "http" | "https")
        || parsed_origin.host_str().filter(|h| !h.is_empty()).is_none()
    {
        return Err("relay origin must be an http(s) URL with a host".to_string());
    }
    if !parsed_origin.username().is_empty()
        || parsed_origin.password().is_some()
        || parsed_origin.query().is_some()
        || parsed_origin.fragment().is_some()
    {
        return Err("relay origin must not carry credentials, a query or a fragment".to_string());
    }
    // The target is validated here too: it is about to be named in a
    // header, and a non-http(s) or hostless target must fail closed
    // before anything is sent, not at the worker.
    parse_relay_target(url)?;
    Ok(origin.to_string())
}

/// Parse and validate one upstream target for the relay envelope.
fn parse_relay_target(url: &str) -> Result<reqwest::Url, String> {
    let target = reqwest::Url::parse(url).map_err(|e| format!("bad upstream url: {e}"))?;
    if !matches!(target.scheme(), "http" | "https") {
        return Err("upstream url must be http(s) to relay".to_string());
    }
    if target.host_str().filter(|host| !host.is_empty()).is_none() {
        return Err("upstream url has no host".to_string());
    }
    Ok(target)
}

/// The `x-relay-*` envelope headers for `target`, exactly as the
/// reference relay client builds them: `x-relay-target` is
/// `<scheme>://<host>[:port]`, `x-relay-path` is path+query, and
/// `x-relay-auth` carries the shared secret when one is configured.
/// Target userinfo and fragment never ride along.
pub fn relay_headers_for(
    target: &str,
    token: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    let target = parse_relay_target(target)?;
    let host = target.host_str().unwrap_or_default();
    // `host_str` drops IPv6 brackets; the worker concatenates this value
    // with the path and fetches it, so the authority must be URL-shaped.
    let authority = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let authority = match target.port() {
        Some(port) => format!("{authority}:{port}"),
        None => authority,
    };
    let path = if target.path().is_empty() {
        "/"
    } else {
        target.path()
    };
    let path = match target.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_string(),
    };
    let mut headers = vec![
        (
            RELAY_TARGET_HEADER.to_string(),
            format!("{}://{authority}", target.scheme()),
        ),
        (RELAY_PATH_HEADER.to_string(), path),
    ];
    if let Some(token) = token.map(str::trim).filter(|token| !token.is_empty()) {
        headers.push((RELAY_AUTH_HEADER.to_string(), token.to_string()));
    }
    Ok(headers)
}

impl Egress {
    /// Resolve the exit for one dispatch, applying the documented precedence:
    /// account `proxy_url` > provider assignment > global upstream chain >
    /// direct (parity: `src/lib/db/proxies/rotation.ts:928@v3.8.55`).
    ///
    /// This is the entry point a request builder uses. Every configured tier
    /// that cannot be built is an `Err`: the caller must fail the request with
    /// [`EGRESS_ERROR_CODE`], never dial from the host address instead.
    pub fn resolve(
        state: &crate::state::AppState,
        provider: &str,
        account: &crate::state::AccountCredential,
    ) -> Result<EgressPlan, String> {
        EgressPlan::resolve_parts_account(
            &state.proxies,
            provider,
            Some(&account.connection_id),
            account.proxy_url.as_deref(),
        )
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    fn entry(id: &str, url: &str, kind: ProxyKind) -> ProxyEntry {
        ProxyEntry {
            id: id.to_string(),
            kind,
            url: url.to_string(),
            label: String::new(),
            enabled: true,
            health: Health::Unknown,
            consecutive_errors: 0,
            latency_ms: None,
            last_used_ms: 0,
        }
    }

    fn http(id: &str) -> ProxyEntry {
        entry(id, "http://user:pw@192.0.2.1:3128", ProxyKind::Http)
    }

    fn socks(id: &str) -> ProxyEntry {
        entry(id, "socks5://user:pw@192.0.2.2:1080", ProxyKind::Socks5)
    }

    fn worker(id: &str) -> ProxyEntry {
        entry(id, "https://relay.example.workers.dev", ProxyKind::CfWorker)
    }

    fn pool_of(entries: Vec<ProxyEntry>) -> ProxyPool {
        let mut pool = ProxyPool::new(5_000, 30_000);
        pool.set_entries(entries);
        pool
    }

    #[test]
    fn a_required_proxy_that_left_the_pool_fails_closed() {
        let mut pool = pool_of(vec![http("p1")]);
        // Required proxy is not in the pool at all.
        let err = pool.resolve("openai", "conn-1", Some("missing"), None, 0).unwrap_err();
        assert_eq!(err, ProxyResolution::RequiredUnavailable("missing".into()));
        assert!(err.message().contains("unavailable"));

        // ...or present but disabled: still fail closed, never direct.
        let mut disabled = http("p1");
        disabled.enabled = false;
        let mut pool = pool_of(vec![disabled]);
        let err = pool.resolve("openai", "conn-1", Some("p1"), None, 0).unwrap_err();
        assert_eq!(err, ProxyResolution::RequiredUnavailable("p1".into()));
    }

    #[test]
    fn a_required_proxy_is_honoured_even_when_marked_failing() {
        let mut pool = pool_of(vec![http("p1")]);
        for _ in 0..FAILING_AFTER_ERRORS {
            pool.record_failure("p1");
        }
        assert!(pool.entry("p1").unwrap().health.is_failing());
        // A required pin is not skipped for health: the operator said "this one".
        let resolved = pool.resolve("openai", "c", Some("p1"), None, 0).unwrap().unwrap();
        assert_eq!(resolved.entry.id, "p1");
        assert!(!resolved.rewrite_to_worker);
    }

    #[test]
    fn an_empty_or_all_unhealthy_pool_fails_closed() {
        // Pool row exists but has no members.
        let mut pool = ProxyPool::new(1_000, 1_000);
        pool.set_strategy("openai", "conn-1", RotationStrategy::RoundRobin);
        assert_eq!(
            pool.resolve("openai", "conn-1", None, None, 0).unwrap_err(),
            ProxyResolution::PoolExhausted
        );

        // Every member failing and none past its cooldown.
        let mut pool = pool_of(vec![http("p1"), socks("p2")]);
        for _ in 0..FAILING_AFTER_ERRORS {
            pool.record_failure("p1");
            pool.record_failure("p2");
        }
        assert_eq!(
            pool.resolve("openai", "conn-1", None, None, 0).unwrap_err(),
            ProxyResolution::PoolExhausted
        );
    }

    #[test]
    fn a_failing_member_is_skipped_while_a_healthy_sibling_exists() {
        let mut pool = pool_of(vec![http("p1"), socks("p2")]);
        for _ in 0..FAILING_AFTER_ERRORS {
            pool.record_failure("p1");
        }
        // Only p2 is eligible now.
        let resolved = pool
            .resolve("openai", "conn-1", None, None, 0)
            .unwrap()
            .expect("a healthy sibling");
        assert_eq!(resolved.entry.id, "p2");

        // Once p1's failing cooldown lapses it becomes eligible again.
        let later = FAILING_COOLDOWN_MS + 1;
        let resolved = pool.resolve("openai", "conn-1", None, None, later).unwrap().unwrap();
        assert!(resolved.entry.id == "p1" || resolved.entry.id == "p2");
    }

    #[test]
    fn round_robin_advances_monotonically_over_the_pool() {
        let mut pool = pool_of(vec![http("p1"), socks("p2"), worker("p3")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::RoundRobin);
        let mut seen = Vec::new();
        for _ in 0..6 {
            let r = pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap();
            seen.push(r.entry.id.clone());
        }
        // Deterministic 3-cycle: every member served, none repeated within a cycle.
        assert_eq!(seen, vec!["p1", "p2", "p3", "p1", "p2", "p3"]);
    }

    #[test]
    fn the_cursor_is_monotonic_and_never_random() {
        let mut pool = pool_of(vec![http("p1"), socks("p2")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::RoundRobin);
        for _ in 0..5 {
            pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap();
        }
        // Two members served five times => the cursor must be at 5, not wrapped
        // to something a random pick could produce.
        let key = scope_key("openai", "conn-1");
        assert_eq!(pool.rotations[&key].cursor, 5);
    }

    #[test]
    fn latency_prefers_the_fastest_and_lets_an_untested_member_win() {
        let mut pool = pool_of(vec![http("slow"), socks("fast")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::Latency);
        pool.record_success("slow", 500);
        pool.record_success("fast", 40);
        let r = pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap();
        assert_eq!(r.entry.id, "fast");

        // A member with no measurement sorts ahead of a measured one.
        pool.set_entries(vec![http("measured"), socks("fresh")]);
        pool.record_success("measured", 1);
        let r = pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap();
        assert_eq!(r.entry.id, "fresh");
    }

    #[test]
    fn sticky_holds_one_member_for_the_window_then_advances() {
        let mut pool = pool_of(vec![http("p1"), socks("p2")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::Sticky);
        // First resolve starts the hold on p1.
        assert_eq!(pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap().entry.id, "p1");
        // Within the window: still p1 (the hold is preserved).
        let within = DEFAULT_STICKY_WINDOW_MINUTES * 60_000 - 1;
        assert_eq!(pool.resolve("openai", "conn-1", None, None, within).unwrap().unwrap().entry.id, "p1");
        // Past the window: advances to the next member and re-arms.
        let after = DEFAULT_STICKY_WINDOW_MINUTES * 60_000 + 1;
        assert_eq!(pool.resolve("openai", "conn-1", None, None, after).unwrap().unwrap().entry.id, "p2");
        // And the new hold sticks too.
        assert_eq!(
            pool.resolve("openai", "conn-1", None, None, after + 1).unwrap().unwrap().entry.id,
            "p2"
        );
    }

    #[test]
    fn session_pins_one_conversation_to_one_member() {
        let mut pool = pool_of(vec![http("p1"), socks("p2"), worker("p3")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::Session);
        let first = pool.resolve("openai", "conn-1", None, Some("ses_aaa"), 0).unwrap().unwrap().entry.id;
        for _ in 0..5 {
            let again = pool.resolve("openai", "conn-1", None, Some("ses_aaa"), 0).unwrap().unwrap().entry.id;
            assert_eq!(again, first, "one conversation must stay on one member");
        }
        // A different conversation may land elsewhere, and roster order does not
        // change the mapping for the first one.
        pool.set_entries(vec![worker("p3"), http("p1"), socks("p2")]);
        let reordered = pool.resolve("openai", "conn-1", None, Some("ses_aaa"), 0).unwrap().unwrap().entry.id;
        assert_eq!(reordered, first, "the entry id, not the position, keys the hash");
    }

    #[test]
    fn session_without_a_correlation_id_falls_back_to_round_robin() {
        let mut pool = pool_of(vec![http("p1"), socks("p2")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::Session);
        let a = pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap().entry.id;
        let b = pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap().entry.id;
        assert_ne!(a, b, "no session key => the deterministic cursor rotates");
    }

    #[test]
    fn strategies_parse_the_upstream_names_and_reject_junk() {
        for name in ["round-robin", "random", "sticky", "latency", "session"] {
            assert_eq!(RotationStrategy::parse(name).unwrap().as_str(), name);
        }
        assert_eq!(RotationStrategy::parse("ROUND_ROBIN").unwrap(), RotationStrategy::RoundRobin);
        assert_eq!(RotationStrategy::parse("nope"), None);
        assert_eq!(RotationStrategy::default(), RotationStrategy::RoundRobin);
    }

    #[test]
    fn the_cf_worker_path_rewrites_the_url_and_keeps_the_path() {
        let (url, origin) = rewrite_for_worker(
            "https://relay.example.workers.dev",
            "https://api.anthropic.com/v1/messages?beta=true",
        )
        .unwrap();
        assert_eq!(url, "https://relay.example.workers.dev/v1/messages?beta=true");
        assert_eq!(origin, "https://api.anthropic.com");
        // A non-default port is preserved in the target origin.
        let (_, origin) = rewrite_for_worker("https://w.workers.dev", "http://127.0.0.1:11434/v1").unwrap();
        assert_eq!(origin, "http://127.0.0.1:11434");

        let mut pool = pool_of(vec![worker("w1")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::RoundRobin);
        let resolved = pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap();
        assert!(resolved.rewrite_to_worker, "the worker takes the rewrite branch, not a tunnel");
        assert_eq!(
            resolved.entry.kind,
            ProxyKind::CfWorker
        );
    }

    #[test]
    fn a_worker_url_is_rejected_as_an_http_tunnel_and_a_tunnel_as_a_worker() {
        // A worker relay has no CONNECT tunnel to build.
        assert!(build_tunnel_client(&worker("w"), 1_000, 1_000).is_err());
        // A tunnel URL is not a plain forward-proxy origin the worker path can
        // use: the worker client only accepts http(s) worker origins, and an
        // http tunnel URL is one, so the *kind* is what must be rejected —
        // `client_for` routes by kind, so a CfWorker entry with an http URL
        // still takes the worker builder and an Http entry never does.
        assert!(build_worker_client(&entry("x", "ftp://w.example", ProxyKind::CfWorker), 1_000, 1_000).is_err());
        assert!(build_worker_client(&entry("y", "https://w.example", ProxyKind::CfWorker), 1_000, 1_000).is_ok());
    }

    #[test]
    fn a_client_is_built_once_per_entry_and_reused() {
        let mut pool = pool_of(vec![http("p1"), socks("p2")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::RoundRobin);
        // Resolving an exit only *picks* it; building the client is lazy and
        // happens on first dispatch, so resolution alone costs no client.
        assert_eq!(pool.client_count(), 0, "lazy: no client before first use");
        pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap();
        assert_eq!(pool.client_count(), 0, "resolving never builds a client");
        pool.client_for("p1").unwrap();
        assert_eq!(pool.client_count(), 1);
        pool.client_for("p2").unwrap();
        assert_eq!(pool.client_count(), 2, "one client per entry");
        for _ in 0..10 {
            pool.client_for("p1").unwrap();
            pool.client_for("p2").unwrap();
        }
        assert_eq!(pool.client_count(), 2, "cached for the pool's life, never per request");
        // Dropping an entry from the roster drops its client too.
        pool.set_entries(vec![http("p1")]);
        assert_eq!(pool.client_count(), 1);
    }

    #[test]
    fn health_records_success_and_repeated_failures() {
        let mut pool = pool_of(vec![http("p1")]);
        pool.record_success("p1", 120);
        assert_eq!(pool.entry("p1").unwrap().health, Health::Ok);
        assert_eq!(pool.entry("p1").unwrap().latency_ms, Some(120));
        pool.record_success("p1", 80);
        assert_eq!(pool.entry("p1").unwrap().latency_ms, Some(110), "rolling average");

        // A fresh entry starts Unknown; errors accumulate without promoting it.
        let mut pool = pool_of(vec![http("p2")]);
        pool.record_failure("p2");
        pool.record_failure("p2");
        assert_eq!(
            pool.entry("p2").unwrap().health,
            Health::Unknown,
            "two errors is not yet failing, and must not read as Ok"
        );
        pool.record_failure("p2");
        assert_eq!(pool.entry("p2").unwrap().health, Health::Failing { count: 3 });
        // A success clears the streak.
        pool.record_success("p2", 10);
        assert_eq!(pool.entry("p2").unwrap().health, Health::Ok);
        assert_eq!(pool.entry("p2").unwrap().consecutive_errors, 0);
    }

    #[test]
    fn snapshots_and_labels_never_leak_the_password() {
        let mut pool = pool_of(vec![entry("p1", "socks5h://alice:super-secret@192.0.2.9:1080", ProxyKind::Socks5)]);
        pool.record_failure("p1");
        pool.record_failure("p1");
        pool.record_failure("p1");
        let snap = pool.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].2, Health::Failing { count: 3 });
        let rendered = format!("{snap:?}");
        assert!(!rendered.contains("super-secret"), "{rendered}");
        assert!(!rendered.contains("alice"), "{rendered}");
        let key = pool.entry("p1").unwrap().egress_key();
        assert_eq!(key, "socks5h://192.0.2.9:1080");
        assert!(!key.contains("alice"));
        assert!(!format!("{pool:?}").contains("super-secret"));
    }

    #[test]
    fn disabled_entries_are_never_candidates_but_the_pool_can_still_serve() {
        let mut disabled = http("p1");
        disabled.enabled = false;
        let mut pool = pool_of(vec![disabled, socks("p2")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::RoundRobin);
        for _ in 0..4 {
            assert_eq!(pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap().entry.id, "p2");
        }
    }

    /// Each scope keeps its own cursor; a roster edit does not reset it.
    #[test]
    fn each_scope_keeps_its_own_cursor() {
        let mut pool = pool_of(vec![http("p1"), socks("p2")]);
        pool.set_strategy("openai", "conn-1", RotationStrategy::RoundRobin);
        pool.set_strategy("openai", "conn-2", RotationStrategy::RoundRobin);
        pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap();
        pool.resolve("openai", "conn-1", None, None, 0).unwrap().unwrap();
        assert_eq!(pool.rotations[&scope_key("openai", "conn-1")].cursor, 2);
        assert_eq!(pool.rotations[&scope_key("openai", "conn-2")].cursor, 0);
    }

    /// The free-lane throttle keys on the EGRESS, not the credential: two
    /// accounts sharing one exit share its budget, and a different exit is
    /// unaffected (parity: `opencodeEgressThrottle.ts`).
    #[test]
    fn the_egress_throttle_is_keyed_on_the_exit_not_the_provider() {
        let mut limits = EgressThrottles::new(3, 0);
        assert!(limits.allow("http://192.0.2.1:3128", 0));
        limits.record("http://192.0.2.1:3128", 0);
        // A second credential on the SAME exit shares that exit's budget.
        assert!(limits.allow("http://192.0.2.1:3128", 1));
        limits.record("http://192.0.2.1:3128", 1);
        assert!(limits.allow("http://192.0.2.1:3128", 2));
        limits.record("http://192.0.2.1:3128", 2);
        assert!(!limits.allow("http://192.0.2.1:3128", 3), "rpm budget spent");
        // A different exit has its own budget.
        assert!(limits.allow("http://192.0.2.2:3128", 3));
        // The window ages out after 60s.
        assert!(limits.allow("http://192.0.2.1:3128", 60_001));
    }

    #[test]
    fn the_egress_throttle_honours_the_min_interval() {
        let mut limits = EgressThrottles::new(60, 350);
        assert_eq!(limits.next_slot_ms("socks5://192.0.2.3:1080", 0), 0);
        limits.record("socks5://192.0.2.3:1080", 0);
        assert_eq!(limits.next_slot_ms("socks5://192.0.2.3:1080", 100), 250);
        assert_eq!(limits.next_slot_ms("socks5://192.0.2.3:1080", 350), 0);
    }

    /// A legacy `proxy_url` is adopted as a pinned entry and dialled, never
    /// dropped: the resolution is idempotent and the id is stable.
    #[test]
    fn a_required_url_is_adopted_as_a_pinned_entry() {
        let mut pool = pool_of(Vec::new());
        let id = pool.adopt_required_url("conn-1", "socks5h://u:pw@192.0.2.1:1080").unwrap();
        let id2 = pool.adopt_required_url("conn-1", "socks5h://u:pw@192.0.2.1:1080").unwrap();
        assert_eq!(id, id2, "re-adopting the same url reuses one entry");
        assert_eq!(pool.entries.len(), 0, "pins never join the general roster");
        assert_eq!(pool.pins.len(), 1, "no duplicate pins");
        assert!(!id.contains("pw"), "pin id must not embed credentials: {id}");
        let resolved = pool
            .resolve("openai", "conn-1", Some(&id), None, 0)
            .unwrap()
            .unwrap();
        assert_eq!(resolved.entry.url, "socks5h://u:pw@192.0.2.1:1080");
        assert!(!resolved.rewrite_to_worker);
        // An unusable url is refused, not silently ignored.
        assert!(pool.adopt_required_url("conn-2", "ftp://junk").is_none());
        // A direct-plan request for another connection must not exit via
        // conn-1's pin: with no roster it resolves direct.
        assert!(pool
            .resolve("openai", "conn-2", None, None, 0)
            .unwrap()
            .is_none());
        // Even with a roster, rotation only sees roster members.
        pool.set_entries(vec![http("roster-1")]);
        for _ in 0..4 {
            let picked = pool
                .resolve("openai", "conn-2", None, None, 0)
                .unwrap()
                .unwrap();
            assert_eq!(picked.entry.id, "roster-1");
        }
    }

    #[test]
    fn adopted_pins_are_bounded_and_replaced_per_connection() {
        let mut pool = pool_of(Vec::new());
        let first = pool
            .adopt_required_url("conn-1", "http://192.0.2.1:3128")
            .unwrap();
        let second = pool
            .adopt_required_url("conn-1", "http://192.0.2.2:3128")
            .unwrap();
        assert_ne!(first, second);
        assert_eq!(pool.pins.len(), 1, "re-adopting replaces the old pin");
        assert!(pool.entry(&first).is_none());
        for i in 0..(MAX_PINS + 10) {
            pool.adopt_required_url(&format!("conn-{i}"), "http://192.0.2.1:3128")
                .unwrap();
        }
        assert!(pool.pins.len() <= MAX_PINS, "pins are capped");
        assert!(pool.clients.len() <= MAX_CLIENTS);
    }

    #[test]
    fn adopting_a_pin_never_evicts_a_colon_sibling_connections_pin() {
        let mut pool = pool_of(Vec::new());
        let sibling = pool
            .adopt_required_url("a:b", "http://192.0.2.1:3128")
            .unwrap();
        pool.adopt_required_url("a", "http://192.0.2.2:3128").unwrap();
        assert!(
            pool.entry(&sibling).is_some(),
            "connection `a` must not evict connection `a:b`'s pin"
        );
        // An unparsable entry's throttle key never echoes its credentials.
        let bad = entry("bad", "http://alice:super-secret@", ProxyKind::Http);
        assert_eq!(bad.egress_key(), "invalid://proxy");
    }

    #[test]
    fn classify_kind_maps_the_schemes() {
        assert_eq!(classify_kind("http://127.0.0.1:3128"), Some(ProxyKind::Http));
        assert_eq!(classify_kind("https://127.0.0.1:3128"), Some(ProxyKind::Http));
        assert_eq!(classify_kind("socks5://127.0.0.1:1080"), Some(ProxyKind::Socks5));
        assert_eq!(classify_kind("socks5h://127.0.0.1:1080"), Some(ProxyKind::Socks5));
        assert_eq!(
            classify_kind("cfworker://relay.example.workers.dev"),
            Some(ProxyKind::CfWorker)
        );
        assert_eq!(classify_kind("ftp://127.0.0.1:21"), None);
        assert_eq!(classify_kind("not a url"), None);
    }
}

/// One parsed proxy endpoint. Kept private: the public vocabulary is [`Egress`].
#[derive(Clone, PartialEq, Eq)]
struct ProxyUrl {
    scheme: ProxyScheme,
    host: String,
    port: u16,
    username: String,
    password: Option<String>,
}

impl std::fmt::Debug for ProxyUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyUrl")
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("has_password", &self.password.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyScheme {
    Http,
    Https,
    Socks5,
    Socks5h,
}

impl ProxyScheme {
    fn parse(scheme: &str) -> Option<Self> {
        match scheme.trim().to_ascii_lowercase().as_str() {
            "http" => Some(Self::Http),
            "https" => Some(Self::Https),
            "socks5" => Some(Self::Socks5),
            "socks5h" => Some(Self::Socks5h),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks5 => "socks5",
            Self::Socks5h => "socks5h",
        }
    }

    fn default_port(self) -> Option<u16> {
        match self {
            Self::Http => Some(80),
            Self::Https => Some(443),
            Self::Socks5 | Self::Socks5h => None,
        }
    }
}

impl ProxyUrl {
    fn parse(raw: &str) -> Result<Self, String> {
        let parsed = reqwest::Url::parse(raw.trim())
            .map_err(|error| format!("invalid proxy URL: {error}"))?;
        let scheme = ProxyScheme::parse(parsed.scheme())
            .ok_or_else(|| format!("unsupported proxy scheme '{}' (use http, socks5 or socks5h)", parsed.scheme()))?;
        // `url::Url::host_str` returns an IPv6 literal bracketed; the display
        // forms re-bracket only where the wire format needs it.
        let host = parsed
            .host_str()
            .filter(|host| !host.is_empty())
            .ok_or_else(|| "proxy URL has no host".to_string())?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let port = parsed
            .port()
            .or_else(|| parsed.port_or_known_default())
            .or_else(|| scheme.default_port())
            .ok_or_else(|| "proxy URL has no port (socks5 needs an explicit one)".to_string())?;
        Ok(Self {
            scheme,
            host,
            port,
            username: parsed.username().to_string(),
            password: parsed.password().map(str::to_string),
        })
    }

    /// `host:port` with an IPv6 literal bracketed, as a tunnel expects.
    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Authority with userinfo, for building the reqwest proxy. Dropping the
    /// credentials here silently turned an authenticated exit into an
    /// anonymous dial the proxy then refused.
    fn authority_with_userinfo(&self) -> String {
        if self.username.is_empty() && self.password.is_none() {
            return self.authority();
        }
        match &self.password {
            Some(password) => format!("{}:{}@{}", self.username, password, self.authority()),
            None => format!("{}@{}", self.username, self.authority()),
        }
    }
}

#[cfg(test)]
mod plan_tests {
    use super::*;
    use crate::server::proxies_admin::{Proxy, ProxyKind as StoredKind, ProxyStore, UpstreamChain};

    fn record(id: &str, kind: StoredKind, url: &str) -> Proxy {
        Proxy {
            id: id.to_string(),
            name: id.to_string(),
            kind,
            url: url.to_string(),
            username: None,
            password: None,
            relay_token: None,
            enabled: true,
            last_ok_ms: None,
            last_error: None,
            latency_ms: None,
        }
    }

    fn store() -> (tempfile::TempDir, ProxyStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ProxyStore::new(dir.path());
        (dir, store)
    }

    #[test]
    fn precedence_is_account_then_provider_then_upstream() {
        let (_dir, store) = store();
        store
            .upsert(record("proxy-provider", StoredKind::Http, "http://10.0.0.2:3128"))
            .unwrap();

        // Tier 4: nothing configured, nothing borrowed.
        let direct = EgressPlan::resolve_parts(&store, "openai", None).unwrap();
        assert!(direct.is_direct());
        assert_eq!(direct.source, EgressSource::Direct);

        // Tier 2: the provider assignment.
        store
            .set_provider_proxy("openai", Some("proxy-provider"))
            .unwrap();
        let provider = EgressPlan::resolve_parts(&store, "openai", None).unwrap();
        assert_eq!(provider.source, EgressSource::Provider);
        assert_eq!(provider.proxy_url(), Some("http://10.0.0.2:3128/"));

        // Tier 1: the account's own URL beats the provider assignment.
        let account =
            EgressPlan::resolve_parts(&store, "openai", Some("socks5h://127.0.0.1:1080")).unwrap();
        assert_eq!(account.source, EgressSource::Account);
        assert_eq!(account.proxy_url(), Some("socks5h://127.0.0.1:1080"));

        // Tier 3: a provider with no assignment falls to the chain.
        store
            .upsert(record("proxy-chain", StoredKind::Http, "http://10.0.0.3:3128"))
            .unwrap();
        store
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: Some("proxy-chain".to_string()),
            })
            .unwrap();
        let chain = EgressPlan::resolve_parts(&store, "anthropic", None).unwrap();
        assert_eq!(chain.source, EgressSource::Upstream);
        assert_eq!(chain.proxy_url(), Some("http://10.0.0.3:3128/"));

        // Account still wins over the chain when the two can compose; here both
        // are tunnels, so the plan refuses rather than dropping one silently.
        assert!(EgressPlan::resolve_parts(&store, "openai", Some("http://127.0.0.1:7890")).is_err());
    }

    #[test]
    fn an_account_relay_pin_beats_the_provider_assignment() {
        let (_dir, store) = store();
        store
            .upsert(record(
                "proxy-provider",
                StoredKind::Http,
                "http://10.0.0.2:3128",
            ))
            .unwrap();
        let mut relay = record("proxy-relay", StoredKind::CfRelay, "https://relay.example");
        relay.relay_token = Some("token".to_string());
        store.upsert(relay).unwrap();
        store
            .set_provider_proxy("openai", Some("proxy-provider"))
            .unwrap();
        store
            .set_account_proxy("conn-1", Some("proxy-relay"))
            .unwrap();

        let pinned =
            EgressPlan::resolve_parts_account(&store, "openai", Some("conn-1"), None).unwrap();
        assert_eq!(pinned.source, EgressSource::Account);
        assert_eq!(
            pinned.relay().map(|(origin, _)| origin),
            Some("https://relay.example")
        );

        // Another account of the same provider keeps the provider exit.
        let other =
            EgressPlan::resolve_parts_account(&store, "openai", Some("conn-2"), None).unwrap();
        assert_eq!(other.source, EgressSource::Provider);

        // A hand-set tunnel URL on the account outranks the pin.
        let tunnel = EgressPlan::resolve_parts_account(
            &store,
            "openai",
            Some("conn-1"),
            Some("socks5h://127.0.0.1:1080"),
        )
        .unwrap();
        assert_eq!(tunnel.proxy_url(), Some("socks5h://127.0.0.1:1080"));
        assert_eq!(tunnel.relay().map(|(origin, _)| origin), None);

        // Deleting the pinned proxy clears the pin instead of failing closed.
        store.remove("proxy-relay").unwrap();
        assert_eq!(store.account_proxy("conn-1"), None);
    }

    #[test]
    fn the_upstream_chain_and_a_relay_compose_into_one_request() {
        let (_dir, store) = store();
        store
            .upsert(record("proxy-chain", StoredKind::Http, "http://10.0.0.9:3128"))
            .unwrap();
        let mut relay = record("proxy-relay", StoredKind::CfRelay, "https://relay.example");
        relay.relay_token = Some("s3cret".to_string());
        store.upsert(relay).unwrap();
        store
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: Some("proxy-chain".to_string()),
            })
            .unwrap();
        store
            .set_provider_proxy("openai", Some("proxy-relay"))
            .unwrap();

        let plan = EgressPlan::resolve_parts(&store, "openai", None).unwrap();
        // Both halves are present: the chain is the reqwest proxy, and the
        // request is addressed to the relay endpoint verbatim with the
        // real target in the x-relay-* envelope (the deployed worker's
        // contract — a path-prefix splice is not routed by it).
        assert_eq!(plan.source, EgressSource::Provider);
        assert_eq!(plan.proxy_url(), Some("http://10.0.0.9:3128/"));
        assert_eq!(
            plan.relay_url_for("https://api.openai.com/v1/chat/completions?stream=true").unwrap(),
            "https://relay.example"
        );
        assert_eq!(
            plan.headers_for("https://api.openai.com/v1/chat/completions?stream=true").unwrap(),
            vec![
                (RELAY_TARGET_HEADER.to_string(), "https://api.openai.com".to_string()),
                (
                    RELAY_PATH_HEADER.to_string(),
                    "/v1/chat/completions?stream=true".to_string()
                ),
                (RELAY_AUTH_HEADER.to_string(), "s3cret".to_string()),
            ]
        );
        // A plan that names a proxy must build one, not silently go direct.
        assert!(plan.build_client(1_000, 5_000).is_ok());
        // The token is a secret even in a Debug line.
        assert!(!format!("{plan:?}").contains("s3cret"));
        assert!(!plan.describe().to_string().contains("s3cret"));
    }

    #[test]
    fn two_tunnels_are_refused_instead_of_silently_collapsed() {
        let (_dir, store) = store();
        store
            .upsert(record("proxy-chain", StoredKind::Http, "http://10.0.0.3:3128"))
            .unwrap();
        store
            .upsert(record("proxy-provider", StoredKind::Http, "http://10.0.0.2:3128"))
            .unwrap();
        store
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: Some("proxy-chain".to_string()),
            })
            .unwrap();
        store
            .set_provider_proxy("openai", Some("proxy-provider"))
            .unwrap();
        let error = EgressPlan::resolve_parts(&store, "openai", None).unwrap_err();
        assert!(error.contains("one proxy per request"), "{error}");
    }

    #[test]
    fn a_configured_proxy_that_cannot_be_built_fails_closed() {
        let (dir, store) = store();
        // Tier 1: an unparsable account URL is an error, not a direct dial.
        let error =
            EgressPlan::resolve_parts(&store, "openai", Some("ftp://127.0.0.1:21")).unwrap_err();
        assert!(error.contains("proxy_url"), "{error}");

        // A store hand-edited into an unusable state must fail too: the record is
        // only re-validated at resolve time for exactly this reason.
        store
            .upsert(record("proxy-p", StoredKind::Http, "http://10.0.0.2:3128"))
            .unwrap();
        store
            .set_provider_proxy("openai", Some("proxy-p"))
            .unwrap();
        let path = dir.path().join(crate::server::proxies_admin::PROXY_STORE_FILE);
        let mut document: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        document["proxies"][0]["url"] = serde_json::json!("ftp://127.0.0.1:21");
        std::fs::write(&path, document.to_string()).unwrap();
        let reloaded = ProxyStore::new(dir.path());
        let error = EgressPlan::resolve_parts(&reloaded, "openai", None).unwrap_err();
        assert!(error.contains("proxy-p") || error.contains("scheme"), "{error}");

        // An enabled chain that names no proxy is a configuration error, never
        // "the chain is off".
        let mut document: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        document["upstream"] = serde_json::json!({"enabled": true});
        std::fs::write(&path, document.to_string()).unwrap();
        let reloaded = ProxyStore::new(dir.path());
        let error = EgressPlan::resolve_parts(&reloaded, "anthropic", None).unwrap_err();
        assert!(error.contains("names no proxy"), "{error}");
    }

    #[test]
    fn a_disabled_assignment_fails_closed_instead_of_going_around_it() {
        let (_dir, store) = store();
        let mut proxy = record("proxy-off", StoredKind::Http, "http://10.0.0.2:3128");
        proxy.enabled = false;
        store.upsert(proxy).unwrap();
        store.set_provider_proxy("openai", Some("proxy-off")).unwrap();
        let error = EgressPlan::resolve_parts(&store, "openai", None).unwrap_err();
        assert!(error.contains("disabled"), "{error}");
    }

    #[test]
    fn the_relay_envelope_keeps_scheme_authority_path_and_query() {
        // The request is addressed to the relay endpoint verbatim; the
        // target moves into headers, never into the relay URL's path.
        assert_eq!(
            rewrite_for_relay("https://relay.example/", "https://api.openai.com/v1/models").unwrap(),
            "https://relay.example"
        );
        assert_eq!(
            rewrite_for_relay("https://relay.example/edge", "http://127.0.0.1:8080/a?b=c").unwrap(),
            "https://relay.example/edge"
        );
        assert_eq!(
            relay_headers_for("http://127.0.0.1:8080/a?b=c", None).unwrap(),
            vec![
                (RELAY_TARGET_HEADER.to_string(), "http://127.0.0.1:8080".to_string()),
                (RELAY_PATH_HEADER.to_string(), "/a?b=c".to_string()),
            ],
            "a tokenless relay sends no auth header"
        );
        assert_eq!(
            relay_headers_for("https://user:pw@api.example/v1/models#frag", Some("tok")).unwrap(),
            vec![
                (RELAY_TARGET_HEADER.to_string(), "https://api.example".to_string()),
                (RELAY_PATH_HEADER.to_string(), "/v1/models".to_string()),
                (RELAY_AUTH_HEADER.to_string(), "tok".to_string()),
            ],
            "target userinfo and fragment never ride the envelope"
        );
        assert_eq!(
            relay_headers_for("http://[::1]:8080/a", None).unwrap()[0].1,
            "http://[::1]:8080",
            "IPv6 authority stays bracketed for the worker's concatenation"
        );
        assert!(rewrite_for_relay("", "https://api.openai.com").is_err());
        assert!(rewrite_for_relay("https://relay.example", "not a url").is_err());
        // Non-http targets and smuggled origin parts are refused, not spliced.
        assert!(rewrite_for_relay("https://relay.example", "file:///etc/passwd").is_err());
        assert!(rewrite_for_relay("https://user:pw@relay.example", "https://api.openai.com").is_err());
        assert!(rewrite_for_relay("https://relay.example#frag", "https://api.openai.com").is_err());
        assert!(rewrite_for_relay("https://relay.example?x=1", "https://api.openai.com").is_err());
        assert!(rewrite_for_worker("https://w.example", "gopher://api.example/").is_err());
    }

    /// The plan client is the credentialed dispatch client for account /
    /// provider / chain egress: it must refuse a cross-origin redirect
    /// like every other dispatch client, not follow it with the provider
    /// key (and relay token) attached.
    #[tokio::test]
    async fn the_plan_client_refuses_cross_origin_redirects() {
        use std::io::{Read, Write};
        fn spawn(handler: impl Fn(&str, u16) -> String + Send + 'static) -> u16 {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            std::thread::spawn(move || {
                for stream in listener.incoming().take(4) {
                    let Ok(mut stream) = stream else { continue };
                    let mut buffer = [0u8; 4096];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                    let _ = stream.write_all(handler(&request, port).as_bytes());
                }
            });
            port
        }
        let other = spawn(|_, _| {
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string()
        });
        let origin = spawn(move |request, _port| {
            if request.contains("/cross") {
                format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{other}/landed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string()
            }
        });
        let plan = EgressPlan::default();
        let client = plan.build_client(1_000, 5_000).unwrap();
        let refused = client
            .get(format!("http://127.0.0.1:{origin}/cross"))
            .header("x-api-key", "test-key")
            .header(RELAY_AUTH_HEADER, "relay-token")
            .send()
            .await;
        assert!(refused.is_err(), "cross-origin redirect must be refused");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absent_or_blank_proxy_url_keeps_the_direct_dial() {
        assert_eq!(Egress::from_proxy_url(None), Egress::Direct);
        assert_eq!(Egress::from_proxy_url(Some("")), Egress::Direct);
        assert_eq!(Egress::from_proxy_url(Some("   ")), Egress::Direct);
        assert!(Egress::from_proxy_url(None).is_direct());
        assert_eq!(Egress::from_proxy_url(None).as_str(), "direct");
        assert_eq!(Egress::Direct.label(), None);
        assert_eq!(Egress::Direct.masked_label(), "direct");
    }

    #[test]
    fn proxy_url_schemes_select_the_matching_tunnel() {
        let http = Egress::from_proxy_url(Some(" http://127.0.0.1:7890 "));
        assert_eq!(http, Egress::HttpConnect { url: "http://127.0.0.1:7890".into() });
        assert_eq!(http.as_str(), "http_connect");
        assert_eq!(http.label().as_deref(), Some("http://127.0.0.1:7890"));

        let https = Egress::from_proxy_url(Some("https://proxy.example:8443"));
        assert_eq!(https.as_str(), "http_connect", "https is a CONNECT scheme");
        assert_eq!(https.label().as_deref(), Some("https://proxy.example:8443"));

        let socks5 = Egress::from_proxy_url(Some("socks5://127.0.0.1:1080"));
        assert_eq!(socks5, Egress::Socks5 { url: "socks5://127.0.0.1:1080".into() });
        assert_eq!(socks5.as_str(), "socks5");

        let socks5h = Egress::from_proxy_url(Some("socks5h://user:pass@127.0.0.1:1080"));
        assert_eq!(
            socks5h,
            Egress::Socks5h { url: "socks5h://user:pass@127.0.0.1:1080".into() }
        );
        assert_eq!(socks5h.as_str(), "socks5h");
        // The accounting identity never carries the userinfo.
        assert_eq!(socks5h.label().as_deref(), Some("socks5h://127.0.0.1:1080"));
    }

    #[test]
    fn socks_dial_url_preserves_dns_resolution_scheme() {
        for url in ["socks5://user:pass@127.0.0.1:1080", "socks5h://127.0.0.1:1080"] {
            let parsed = ProxyUrl::parse(url).unwrap();
            assert_eq!(proxy_dial_url(&parsed), url);
        }
    }

    #[test]
    fn proxy_urls_are_validated_and_ipv6_hosts_survive_parsing() {
        assert!(validate_proxy_url("http://127.0.0.1:3128").is_ok());
        assert!(validate_proxy_url("socks5://user:pass@127.0.0.1:1080").is_ok());
        assert!(validate_proxy_url("socks5h://[::1]:1080").is_ok());
        assert!(validate_proxy_url("socks5://127.0.0.1").is_err(), "no default SOCKS port");
        assert!(validate_proxy_url("ftp://127.0.0.1:21").is_err());
        assert!(validate_proxy_url("not a url").is_err());
        // Masked display values must never be written back as real exits.
        for masked in [
            "http://192.0.*.*:3128",
            "http://p***.example.com:3128",
            "http://user:****@proxy.example:3128",
            "socks5://••••@127.0.0.1:1080",
            "<unparsable-proxy>",
        ] {
            assert!(proxy_url_looks_masked(masked), "{masked}");
            let err = validate_proxy_url(masked).unwrap_err();
            assert!(err.contains("masked"), "{masked}: {err}");
        }
        assert!(!proxy_url_looks_masked("socks5://user:pass@127.0.0.1:1080"));

        let ipv6 = Egress::from_proxy_url(Some("socks5h://[::1]:1080"));
        assert_eq!(ipv6.label().as_deref(), Some("socks5h://[::1]:1080"));
    }

    #[test]
    fn status_labels_mask_the_password_and_most_of_the_host() {
        let egress = Egress::from_proxy_url(Some("http://alice:super-secret@192.0.2.10:3128"));
        let masked = egress.masked_label();
        assert!(masked.starts_with("http://192.0.*.*:3128"), "{masked}");
        assert!(!masked.contains("super-secret"), "{masked}");
        assert!(!masked.contains("alice"), "{masked}");
        assert!(mask_proxy_url("socks5h://alice:hunter2@p.example.com:1080")
            .starts_with("socks5h://p***.example.com:1080"));
        // An egress label is masked the same way before display.
        assert_eq!(
            mask_egress_label("http://127.0.0.1:3128"),
            "http://127.0.*.*:3128"
        );
        // Debug output must not leak the credentials either.
        let debug = format!("{egress:?}");
        assert!(!debug.contains("super-secret"), "{debug}");
        assert!(!debug.contains("alice"), "{debug}");
        // An unparsable URL is never echoed (it may contain the password).
        assert_eq!(mask_proxy_url("garbage://user:secret@"), "<unparsable-proxy>");
        // IPv6: one segment survives, not the /48.
        let masked = mask_proxy_url("socks5h://alice:hunter2@[2001:db8:85a3::8a2e:370:7334]:1080");
        assert!(!masked.contains("db8"), "{masked}");
        assert!(!masked.contains("85a3"), "{masked}");
        assert!(!masked.contains("hunter2"), "{masked}");
    }
}
