//! Search executors: one normalized `/v1/search` request/response shape
//! translated to the wire formats of the common JSON search APIs
//! (Tavily, Exa, Brave, Serper).
//!
//! This module is pure translation — no I/O. The handler in
//! `server::chat` owns auth, the model allow-list, candidate/failover
//! selection and the egress dispatch, so search traffic leaves through
//! exactly the same exit resolution as chat traffic.
//!
//! A connection becomes search-capable when it carries an explicit
//! `searchProvider` tag, when its provider id is one of the known search
//! providers, or when its base URL host is a known search API host.
//! Anything else keeps the old generic passthrough behaviour.

use serde_json::{json, Map, Value};

/// The search wire formats this gateway can translate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    Tavily,
    Exa,
    Brave,
    Serper,
}

impl SearchKind {
    pub fn id(self) -> &'static str {
        match self {
            SearchKind::Tavily => "tavily",
            SearchKind::Exa => "exa",
            SearchKind::Brave => "brave",
            SearchKind::Serper => "serper",
        }
    }

    /// Parse an explicit `searchProvider` tag (case-insensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            // The dashboard catalogue names these `tavily-search` etc.
            "tavily" | "tavily-search" => Some(SearchKind::Tavily),
            "exa" | "exa-search" => Some(SearchKind::Exa),
            "brave" | "brave-search" => Some(SearchKind::Brave),
            "serper" | "serper-search" => Some(SearchKind::Serper),
            _ => None,
        }
    }

    /// Provider ids that are search providers by construction.
    pub fn for_provider(provider: &str) -> Option<Self> {
        Self::parse(provider)
    }

    /// Known search API hosts, so a connection pointed at one is
    /// search-capable even under a custom provider id.
    pub fn for_base_url(base_url: &str) -> Option<Self> {
        let host = base_url
            .split("://")
            .nth(1)
            .unwrap_or(base_url)
            .split(['/', ':', '?', '#'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match host.as_str() {
            "api.tavily.com" => Some(SearchKind::Tavily),
            "api.exa.ai" => Some(SearchKind::Exa),
            "api.search.brave.com" => Some(SearchKind::Brave),
            "google.serper.dev" => Some(SearchKind::Serper),
            _ => None,
        }
    }

    /// Resolve the kind for one connection: explicit tag wins, then the
    /// provider id, then the base URL host. An explicit tag that does
    /// not parse means "not a search connection" rather than a guess.
    pub fn resolve(
        tag: Option<&str>,
        provider: &str,
        base_url: Option<&str>,
    ) -> Option<Self> {
        if let Some(tag) = tag.map(str::trim).filter(|t| !t.is_empty()) {
            return Self::parse(tag);
        }
        Self::for_provider(provider)
            .or_else(|| base_url.and_then(Self::for_base_url))
    }

    /// Default API base when a connection/config carries none.
    pub fn default_base(self) -> &'static str {
        match self {
            SearchKind::Tavily => "https://api.tavily.com",
            SearchKind::Exa => "https://api.exa.ai",
            SearchKind::Brave => "https://api.search.brave.com/res/v1",
            SearchKind::Serper => "https://google.serper.dev",
        }
    }

    fn max_results_cap(self) -> u64 {
        match self {
            // Tavily and Brave both cap a page at 20.
            SearchKind::Tavily | SearchKind::Brave => 20,
            SearchKind::Exa | SearchKind::Serper => 100,
        }
    }
}

/// Normalized search request, parsed from the client body. Unknown
/// client fields are dropped; `provider_options` is the explicit
/// escape hatch merged into the upstream body last.
#[derive(Debug, Clone)]
pub struct SearchRequest {
    pub query: String,
    pub max_results: u64,
    pub country: Option<String>,
    pub language: Option<String>,
    /// day | week | month | year (also accepts pd/pw/pm/py and qdr:*).
    pub freshness: Option<String>,
    pub include_domains: Vec<String>,
    pub exclude_domains: Vec<String>,
    pub topic: Option<String>,
    pub depth: Option<String>,
    pub include_answer: bool,
    pub provider_options: Map<String, Value>,
}

fn str_field(body: &Value, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        body.get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

fn str_list(body: &Value, names: &[&str]) -> Vec<String> {
    for name in names {
        if let Some(items) = body.get(name).and_then(Value::as_array) {
            return items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    Vec::new()
}

/// Normalize the freshness spellings the four providers use into
/// day/week/month/year.
fn normalize_freshness(raw: &str) -> Option<String> {
    let v = raw.trim().to_ascii_lowercase();
    let v = v.strip_prefix("qdr:").unwrap_or(&v);
    match v {
        "day" | "pd" | "d" | "past_day" | "past-day" => Some("day".into()),
        "week" | "pw" | "w" | "past_week" | "past-week" => Some("week".into()),
        "month" | "pm" | "m" | "past_month" | "past-month" => Some("month".into()),
        "year" | "py" | "y" | "past_year" | "past-year" => Some("year".into()),
        _ => None,
    }
}

impl SearchRequest {
    /// `None` when the body carries no query — the caller then keeps
    /// the legacy passthrough behaviour for explicit providers.
    pub fn parse(body: &Value) -> Option<Self> {
        let query = str_field(body, &["query", "q", "input"])?;
        let max_results = ["max_results", "maxResults", "count", "num", "numResults"]
            .iter()
            .find_map(|name| body.get(name).and_then(Value::as_u64))
            .unwrap_or(10)
            .clamp(1, 100);
        Some(Self {
            query,
            max_results,
            country: str_field(body, &["country", "gl"]),
            language: str_field(body, &["language", "search_lang", "hl", "lang"]),
            freshness: str_field(body, &["freshness", "time_range", "tbs"])
                .and_then(|f| normalize_freshness(&f)),
            include_domains: str_list(body, &["include_domains", "includeDomains"]),
            exclude_domains: str_list(body, &["exclude_domains", "excludeDomains"]),
            topic: str_field(body, &["topic"]),
            depth: str_field(body, &["depth", "search_depth", "searchDepth"]),
            include_answer: body
                .get("include_answer")
                .or_else(|| body.get("includeAnswer"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            provider_options: body
                .get("provider_options")
                .or_else(|| body.get("providerOptions"))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
        })
    }
}

/// One upstream call, ready for the shared egress dispatch.
pub struct UpstreamSearch {
    pub method: reqwest::Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<bytes::Bytes>,
}

fn join_url(base: &str, path: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with(path) {
        base.to_string()
    } else {
        format!("{base}{path}")
    }
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn merge_options(body: &mut Value, options: &Map<String, Value>) {
    if let Some(object) = body.as_object_mut() {
        for (key, value) in options {
            object.insert(key.clone(), value.clone());
        }
    }
}

/// Translate the normalized request into one provider's wire shape.
/// `api_key` is the connection's credential (API key or OAuth access
/// token); a missing key still dispatches without an auth header so
/// the upstream's own verdict surfaces, matching passthrough.
pub fn build_request(
    kind: SearchKind,
    base_url: &str,
    api_key: Option<&str>,
    req: &SearchRequest,
) -> UpstreamSearch {
    let count = req.max_results.min(kind.max_results_cap());
    let key = api_key.map(str::trim).filter(|k| !k.is_empty());
    let mut headers = vec![("accept".to_string(), "application/json".to_string())];
    match kind {
        SearchKind::Tavily => {
            if let Some(key) = key {
                headers.push(("authorization".into(), format!("Bearer {key}")));
            }
            headers.push(("content-type".into(), "application/json".into()));
            let mut body = json!({
                "query": req.query,
                "max_results": count,
            });
            if let Some(depth) = &req.depth {
                body["search_depth"] = json!(depth);
            }
            if let Some(topic) = &req.topic {
                body["topic"] = json!(topic);
            }
            if let Some(freshness) = &req.freshness {
                body["time_range"] = json!(freshness);
            }
            if !req.include_domains.is_empty() {
                body["include_domains"] = json!(req.include_domains);
            }
            if !req.exclude_domains.is_empty() {
                body["exclude_domains"] = json!(req.exclude_domains);
            }
            if req.include_answer {
                body["include_answer"] = json!(true);
            }
            merge_options(&mut body, &req.provider_options);
            UpstreamSearch {
                method: reqwest::Method::POST,
                url: join_url(base_url, "/search"),
                headers,
                body: Some(bytes::Bytes::from(body.to_string())),
            }
        }
        SearchKind::Exa => {
            if let Some(key) = key {
                headers.push(("x-api-key".into(), key.to_string()));
            }
            headers.push(("content-type".into(), "application/json".into()));
            // Highlights give a query-relevant snippet without paying
            // for full page text on every result.
            let mut body = json!({
                "query": req.query,
                "numResults": count,
                "contents": { "highlights": true },
            });
            if !req.include_domains.is_empty() {
                body["includeDomains"] = json!(req.include_domains);
            }
            if !req.exclude_domains.is_empty() {
                body["excludeDomains"] = json!(req.exclude_domains);
            }
            if let Some(topic) = &req.topic {
                body["category"] = json!(topic);
            }
            merge_options(&mut body, &req.provider_options);
            UpstreamSearch {
                method: reqwest::Method::POST,
                url: join_url(base_url, "/search"),
                headers,
                body: Some(bytes::Bytes::from(body.to_string())),
            }
        }
        SearchKind::Brave => {
            if let Some(key) = key {
                headers.push(("x-subscription-token".into(), key.to_string()));
            }
            let mut params = vec![
                ("q".to_string(), req.query.clone()),
                ("count".to_string(), count.to_string()),
                // Snippets come back as plain text, no <strong> markup.
                ("text_decorations".to_string(), "false".to_string()),
            ];
            if let Some(country) = &req.country {
                params.push(("country".into(), country.clone()));
            }
            if let Some(language) = &req.language {
                params.push(("search_lang".into(), language.clone()));
            }
            if let Some(freshness) = &req.freshness {
                let code = match freshness.as_str() {
                    "day" => "pd",
                    "week" => "pw",
                    "month" => "pm",
                    _ => "py",
                };
                params.push(("freshness".into(), code.into()));
            }
            for (name, value) in &req.provider_options {
                if let Some(value) = value.as_str() {
                    params.push((name.clone(), value.to_string()));
                } else if let Some(value) = value.as_u64() {
                    params.push((name.clone(), value.to_string()));
                } else if let Some(value) = value.as_bool() {
                    params.push((name.clone(), value.to_string()));
                }
            }
            let query = params
                .iter()
                .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
                .collect::<Vec<_>>()
                .join("&");
            UpstreamSearch {
                method: reqwest::Method::GET,
                url: format!("{}?{query}", join_url(base_url, "/web/search")),
                headers,
                body: None,
            }
        }
        SearchKind::Serper => {
            if let Some(key) = key {
                headers.push(("x-api-key".into(), key.to_string()));
            }
            headers.push(("content-type".into(), "application/json".into()));
            let mut body = json!({
                "q": req.query,
                "num": count,
            });
            if let Some(country) = &req.country {
                body["gl"] = json!(country.to_ascii_lowercase());
            }
            if let Some(language) = &req.language {
                body["hl"] = json!(language);
            }
            if let Some(freshness) = &req.freshness {
                let code = match freshness.as_str() {
                    "day" => "qdr:d",
                    "week" => "qdr:w",
                    "month" => "qdr:m",
                    _ => "qdr:y",
                };
                body["tbs"] = json!(code);
            }
            merge_options(&mut body, &req.provider_options);
            UpstreamSearch {
                method: reqwest::Method::POST,
                url: join_url(base_url, "/search"),
                headers,
                body: Some(bytes::Bytes::from(body.to_string())),
            }
        }
    }
}

fn clean_snippet(raw: &str) -> String {
    // Brave can still decorate despite text_decorations=false on some
    // result types; strip the highlight tags, keep the text.
    raw.replace("<strong>", "").replace("</strong>", "")
}

fn result_row(
    title: Option<&str>,
    url: Option<&str>,
    snippet: Option<String>,
    score: Option<f64>,
    published_at: Option<&str>,
) -> Option<Value> {
    let url = url.map(str::trim).filter(|u| !u.is_empty())?;
    let mut row = json!({
        "title": title.unwrap_or_default(),
        "url": url,
        "snippet": snippet.map(|s| clean_snippet(&s)).unwrap_or_default(),
    });
    if let Some(score) = score {
        row["score"] = json!(score);
    }
    if let Some(published) = published_at.map(str::trim).filter(|p| !p.is_empty()) {
        row["published_at"] = json!(published);
    }
    Some(row)
}

/// Normalize one provider response into
/// `{object, query, provider, results:[{title,url,snippet,score?}], answer?}`.
/// Returns `None` when the body is not the shape this provider
/// documents — the caller treats that as a failed attempt and fails
/// over instead of relaying an unparseable "success".
pub fn normalize_response(kind: SearchKind, req: &SearchRequest, body: &Value) -> Option<Value> {
    let mut answer: Option<String> = None;
    let results: Vec<Value> = match kind {
        SearchKind::Tavily => {
            answer = body
                .get("answer")
                .and_then(Value::as_str)
                .map(str::to_string);
            body.get("results")?
                .as_array()?
                .iter()
                .filter_map(|r| {
                    result_row(
                        r.get("title").and_then(Value::as_str),
                        r.get("url").and_then(Value::as_str),
                        r.get("content").and_then(Value::as_str).map(str::to_string),
                        r.get("score").and_then(Value::as_f64),
                        r.get("published_date").and_then(Value::as_str),
                    )
                })
                .collect()
        }
        SearchKind::Exa => body
            .get("results")?
            .as_array()?
            .iter()
            .filter_map(|r| {
                let snippet = r
                    .get("highlights")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" … ")
                    })
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        r.get("text")
                            .or_else(|| r.get("summary"))
                            .or_else(|| r.get("snippet"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    });
                result_row(
                    r.get("title").and_then(Value::as_str),
                    r.get("url").and_then(Value::as_str),
                    snippet,
                    r.get("score").and_then(Value::as_f64),
                    r.get("publishedDate").and_then(Value::as_str),
                )
            })
            .collect(),
        SearchKind::Brave => body
            .pointer("/web/results")?
            .as_array()?
            .iter()
            .filter_map(|r| {
                result_row(
                    r.get("title").and_then(Value::as_str),
                    r.get("url").and_then(Value::as_str),
                    r.get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    None,
                    r.get("page_age")
                        .or_else(|| r.get("age"))
                        .and_then(Value::as_str),
                )
            })
            .collect(),
        SearchKind::Serper => {
            answer = body
                .pointer("/answerBox/answer")
                .or_else(|| body.pointer("/answerBox/snippet"))
                .and_then(Value::as_str)
                .map(str::to_string);
            body.get("organic")?
                .as_array()?
                .iter()
                .filter_map(|r| {
                    result_row(
                        r.get("title").and_then(Value::as_str),
                        r.get("link").and_then(Value::as_str),
                        r.get("snippet").and_then(Value::as_str).map(str::to_string),
                        None,
                        r.get("date").and_then(Value::as_str),
                    )
                })
                .collect()
        }
    };
    let mut out = json!({
        "object": "search",
        "query": req.query,
        "provider": kind.id(),
        "results": results,
    });
    if let Some(answer) = answer.filter(|a| !a.trim().is_empty()) {
        out["answer"] = json!(answer);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> SearchRequest {
        SearchRequest::parse(&json!({
            "query": "rust gateway",
            "max_results": 50,
            "country": "DE",
            "language": "de",
            "freshness": "week",
            "include_domains": ["example.com"],
        }))
        .unwrap()
    }

    #[test]
    fn kind_resolution_prefers_explicit_tag() {
        assert_eq!(
            SearchKind::resolve(Some("exa"), "tavily", None),
            Some(SearchKind::Exa)
        );
        assert_eq!(
            SearchKind::resolve(None, "openai-compatible-x", Some("https://api.tavily.com")),
            Some(SearchKind::Tavily)
        );
        assert_eq!(SearchKind::resolve(Some("bogus"), "tavily", None), None);
        assert_eq!(SearchKind::resolve(None, "openai", Some("https://api.openai.com/v1")), None);
    }

    #[test]
    fn tavily_translation_caps_and_auth() {
        let up = build_request(SearchKind::Tavily, "https://api.tavily.com/", Some("k1"), &req());
        assert_eq!(up.url, "https://api.tavily.com/search");
        assert!(up.headers.contains(&("authorization".into(), "Bearer k1".into())));
        let body: Value = serde_json::from_slice(&up.body.unwrap()).unwrap();
        assert_eq!(body["query"], "rust gateway");
        assert_eq!(body["max_results"], 20, "tavily page cap");
        assert_eq!(body["time_range"], "week");
        assert_eq!(body["include_domains"][0], "example.com");
    }

    #[test]
    fn exa_translation_uses_num_results_and_key_header() {
        let up = build_request(SearchKind::Exa, "https://api.exa.ai", Some("k2"), &req());
        assert!(up.headers.contains(&("x-api-key".into(), "k2".into())));
        let body: Value = serde_json::from_slice(&up.body.unwrap()).unwrap();
        assert_eq!(body["numResults"], 50);
        assert_eq!(body["includeDomains"][0], "example.com");
    }

    #[test]
    fn brave_translation_is_a_get_with_encoded_query() {
        let mut r = req();
        r.query = "a+b & c?".into();
        let up = build_request(
            SearchKind::Brave,
            "https://api.search.brave.com/res/v1",
            Some("k3"),
            &r,
        );
        assert_eq!(up.method, reqwest::Method::GET);
        assert!(up.url.starts_with("https://api.search.brave.com/res/v1/web/search?q=a%2Bb%20%26%20c%3F"), "{}", up.url);
        assert!(up.url.contains("count=20"), "{}", up.url);
        assert!(up.url.contains("freshness=pw"), "{}", up.url);
        assert!(up.headers.contains(&("x-subscription-token".into(), "k3".into())));
        assert!(up.body.is_none());
    }

    #[test]
    fn serper_translation_maps_country_and_freshness() {
        let up = build_request(SearchKind::Serper, "https://google.serper.dev/search", Some("k4"), &req());
        assert_eq!(up.url, "https://google.serper.dev/search", "no doubled path");
        let body: Value = serde_json::from_slice(&up.body.unwrap()).unwrap();
        assert_eq!(body["q"], "rust gateway");
        assert_eq!(body["num"], 50);
        assert_eq!(body["gl"], "de");
        assert_eq!(body["hl"], "de");
        assert_eq!(body["tbs"], "qdr:w");
    }

    #[test]
    fn responses_normalize_to_one_shape() {
        let r = req();
        let tavily = normalize_response(
            SearchKind::Tavily,
            &r,
            &json!({"answer": "42", "results": [
                {"title": "T", "url": "https://a.example", "content": "snip", "score": 0.9}
            ]}),
        )
        .unwrap();
        assert_eq!(tavily["provider"], "tavily");
        assert_eq!(tavily["answer"], "42");
        assert_eq!(tavily["results"][0]["snippet"], "snip");
        assert_eq!(tavily["results"][0]["score"], 0.9);

        let brave = normalize_response(
            SearchKind::Brave,
            &r,
            &json!({"web": {"results": [
                {"title": "B", "url": "https://b.example", "description": "a <strong>hit</strong>"}
            ]}}),
        )
        .unwrap();
        assert_eq!(brave["results"][0]["snippet"], "a hit");
        assert!(brave["results"][0].get("score").is_none());

        let serper = normalize_response(
            SearchKind::Serper,
            &r,
            &json!({"organic": [{"title": "S", "link": "https://s.example", "snippet": "x"}]}),
        )
        .unwrap();
        assert_eq!(serper["results"][0]["url"], "https://s.example");

        let exa = normalize_response(
            SearchKind::Exa,
            &r,
            &json!({"results": [{"title": "E", "url": "https://e.example",
                "highlights": ["one", "two"], "score": 0.5, "publishedDate": "2026-01-01"}]}),
        )
        .unwrap();
        assert_eq!(exa["results"][0]["snippet"], "one … two");
        assert_eq!(exa["results"][0]["published_at"], "2026-01-01");

        // Wrong shape is a failed attempt, not an empty success.
        assert!(normalize_response(SearchKind::Tavily, &r, &json!({"nope": []})).is_none());
    }

    #[test]
    fn request_parse_accepts_aliases_and_rejects_queryless() {
        assert!(SearchRequest::parse(&json!({"model": "tavily/search"})).is_none());
        let r = SearchRequest::parse(&json!({"q": "x", "count": 3, "tbs": "qdr:m"})).unwrap();
        assert_eq!(r.max_results, 3);
        assert_eq!(r.freshness.as_deref(), Some("month"));
    }
}
