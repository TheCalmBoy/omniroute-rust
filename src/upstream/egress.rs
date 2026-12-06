//! Egress plumbing: how an upstream request leaves this host.
//!
//! This module is deliberately transport-free: it parses, classifies and masks
//! proxy URLs, and nothing here dials a socket. The dialling side (the SOCKS5 /
//! HTTP CONNECT tunnel) was part of the deleted Bun/BoringSSL free-lane
//! transport; proxy support is rebuilt separately.
//!
//! The vocabulary is:
//! * [`Egress`] — the resolved exit for one connection (`direct`, `http_connect`,
//!   `socks5`, `socks5h`).
//! * [`validate_proxy_url`] — accept/reject a proxy URL before it is stored.
//! * [`mask_proxy_url`] / [`mask_egress_label`] — display forms that never leak
//!   the userinfo, since a proxy URL carries `user:pass`.

use std::net::IpAddr;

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
    /// Tunnel through a SOCKS5 proxy that resolves the target hostname itself
    /// (`socks5://user:pass@host:port`), per the configured scheme contract.
    Socks5 { url: String },
    /// Tunnel through a SOCKS5 proxy with local name resolution
    /// (`socks5h://...`), per the configured scheme contract.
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

impl Egress {
    /// Resolve a connection's optional `proxy_url` into an egress.
    ///
    /// The URL scheme selects the tunnel: `http`/`https` → HTTP CONNECT,
    /// `socks5` → proxy-side resolution, `socks5h` → local resolution. An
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
/// octets, an IPv6 literal keeps its prefix, a hostname keeps its first
/// character and its domain suffix.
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
                let segments = v6.segments();
                format!("{:x}:{:x}:{:x}:…", segments[0], segments[1], segments[2])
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

/// Validate a proxy URL before it is accepted into a connection's config.
pub fn validate_proxy_url(url: &str) -> Result<(), String> {
    ProxyUrl::parse(url).map(|_| ())
}

/// Error code reported when a downstream dispatch never reached the upstream
/// because its egress (proxy tunnel) failed. It is retryable through another
/// exit and says nothing about the credential or the model, so it must stay
/// distinguishable from a bad gateway.
pub const EGRESS_ERROR_CODE: &str = "free_lane_egress";

/// One parsed proxy endpoint. Kept private: the public vocabulary is [`Egress`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProxyUrl {
    scheme: ProxyScheme,
    host: String,
    port: u16,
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
        Ok(Self { scheme, host, port })
    }

    /// `host:port` with an IPv6 literal bracketed, as a tunnel expects.
    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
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
    fn proxy_urls_are_validated_and_ipv6_hosts_survive_parsing() {
        assert!(validate_proxy_url("http://127.0.0.1:3128").is_ok());
        assert!(validate_proxy_url("socks5://user:pass@127.0.0.1:1080").is_ok());
        assert!(validate_proxy_url("socks5h://[::1]:1080").is_ok());
        assert!(validate_proxy_url("socks5://127.0.0.1").is_err(), "no default SOCKS port");
        assert!(validate_proxy_url("ftp://127.0.0.1:21").is_err());
        assert!(validate_proxy_url("not a url").is_err());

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
    }
}
