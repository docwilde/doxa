//! Host WebFetch tool with DNS/IP SSRF blocking and offline gating.

use crate::{ScrubFn, ToolOutcome};
use doxa_isolation::Profile;
use futures_util::future::BoxFuture;
use reqwest::header::LOCATION;
use reqwest::redirect::Policy;
use reqwest::StatusCode;
use serde_json::{json, Map, Value};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use url::{Host, Url};

const MAX_URL_BYTES: usize = 4096;
const MAX_REDIRECTS: usize = 5;
const MAX_BODY_BYTES: usize = 512 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const DNS_TIMEOUT: Duration = Duration::from_secs(10);
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(25);
const USER_AGENT: &str = "Mozilla/5.0 (compatible; doxa-webfetch/1.0)";

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn webfetch_definition() -> Value {
    json!({"type":"function","function":{
        "name":"WebFetch",
        "description":"Fetch a public HTTP/HTTPS URL (GET only). Unavailable in offline isolation.",
        "parameters":{"type":"object","properties":{"url":{"type":"string"}},"required":["url"],"additionalProperties":false}
    }})
}

/// Validate WebFetch JSON arguments and enforce syntactic URL safety rules.
pub fn parse_and_validate_url(args: &Map<String, Value>) -> Result<Url, String> {
    if args.keys().any(|key| key != "url") {
        return Err("unexpected argument for WebFetch".to_owned());
    }
    let raw = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "url string is required".to_owned())?;
    if raw.is_empty() || raw.len() > MAX_URL_BYTES {
        return Err("url must be between 1 and 4096 bytes".to_owned());
    }
    if raw.chars().any(char::is_control) || raw != raw.trim() {
        return Err("url must not contain control characters or surrounding whitespace".to_owned());
    }
    let url = Url::parse(raw).map_err(|_| "invalid url".to_owned())?;
    validate_target_url(&url)?;
    Ok(url)
}

fn validate_target_url(url: &Url) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https URLs are allowed".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL credentials are not allowed".to_owned());
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "url host is required".to_owned())?;
    if is_blocked_hostname(host) {
        return Err("local and internal hostnames are blocked".to_owned());
    }
    let port = url
        .port_or_known_default()
        .filter(|&p| p != 0)
        .ok_or_else(|| "url port is invalid".to_owned())?;
    let _ = port;
    Ok(())
}

fn is_blocked_hostname(host: &str) -> bool {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    normalized.is_empty()
        || normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized == "local"
        || normalized.ends_with(".local")
        || normalized == "internal"
        || normalized.ends_with(".internal")
}

/// Return true if `ip` belongs to loopback, private, link-local, metadata,
/// CGNAT, documentation, benchmarking, multicast, reserved, or embedded blocked ranges.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0
        || a == 10
        || (a == 100 && (64..=127).contains(&b))
        || a == 127
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped);
    }
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    let seg = ip.segments();
    // IPv4-compatible ::/96 (deprecated)
    if seg[0..6] == [0; 6] {
        return true;
    }
    // IPv4-translated ::ffff:0:0/96 (RFC 2765)
    if seg[0..5] == [0, 0, 0, 0, 0xffff] && seg[5] == 0 {
        return is_blocked_ipv4(embedded_ipv4(seg[6], seg[7]));
    }
    // NAT64 well-known 64:ff9b::/96
    if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6] == [0; 4] {
        return is_blocked_ipv4(embedded_ipv4(seg[6], seg[7]));
    }
    // Unique-local fc00::/7, link-local fe80::/10, deprecated site-local fec0::/10, multicast ff00::/8
    if (seg[0] & 0xfe00) == 0xfc00
        || (seg[0] & 0xffc0) == 0xfe80
        || (seg[0] & 0xffc0) == 0xfec0
        || (seg[0] & 0xff00) == 0xff00
    {
        return true;
    }
    // Discard 100::/64, NAT64 local 64:ff9b:1::/48, 6to4 2002::/16, Teredo 2001::/32, doc 2001:db8::/32
    (seg[0] == 0x0100 && seg[1..4] == [0; 3])
        || (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001)
        || seg[0] == 0x2002
        || (seg[0] == 0x2001 && (seg[1] == 0x0000 || seg[1] == 0x0db8))
}

fn embedded_ipv4(hi: u16, lo: u16) -> Ipv4Addr {
    Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8)
}

#[derive(Clone, Debug)]
struct FetchPolicy {
    #[cfg(test)]
    allow_test_origin: Option<(String, u16, SocketAddr)>,
}

impl FetchPolicy {
    fn production() -> Self {
        Self {
            #[cfg(test)]
            allow_test_origin: None,
        }
    }

    #[cfg(test)]
    fn matches_test_origin(&self, domain: &str, port: u16) -> Option<SocketAddr> {
        self.allow_test_origin
            .as_ref()
            .filter(|(host, p, _)| *p == port && host.eq_ignore_ascii_case(domain))
            .map(|(_, _, addr)| *addr)
    }
}

#[derive(Debug)]
enum ResolvedTarget {
    IpLiteral,
    Domain { domain: String, addrs: Vec<SocketAddr> },
}

#[derive(Debug)]
struct StepError {
    category: &'static str,
    message: String,
}

impl StepError {
    fn new(category: &'static str, message: impl Into<String>) -> Self {
        Self { category, message: message.into() }
    }
}

/// Fetch a public HTTP/HTTPS URL (GET only) with per-hop SSRF IP verification,
/// bounded response streaming, HTML text extraction, and fail-closed scrubbing.
pub async fn execute_webfetch(
    url: &Url,
    profile: Profile,
    cancel: &AtomicBool,
    scrub: ScrubFn<'_>,
) -> Result<ToolOutcome, ()> {
    execute_webfetch_with_policy(url, profile, cancel, scrub, FetchPolicy::production()).await
}

#[cfg(test)]
async fn execute_webfetch_for_test(
    url: &Url,
    profile: Profile,
    cancel: &AtomicBool,
    scrub: ScrubFn<'_>,
    allow_test_origin: Option<(String, u16, SocketAddr)>,
) -> Result<ToolOutcome, ()> {
    execute_webfetch_with_policy(
        url,
        profile,
        cancel,
        scrub,
        FetchPolicy { allow_test_origin },
    )
    .await
}

async fn execute_webfetch_with_policy(
    url: &Url,
    profile: Profile,
    cancel: &AtomicBool,
    scrub: ScrubFn<'_>,
    policy: FetchPolicy,
) -> Result<ToolOutcome, ()> {
    let internet_allowed = matches!(profile, Profile::Native | Profile::DockerOpen)
        && doxa_isolation::task_internet_allowed().unwrap_or(false);
    if !internet_allowed {
        return Ok(ToolOutcome::err(
            "WebFetch is unavailable in offline or hardened isolation",
            json!({"is_error": true, "error": "webfetch_blocked_isolation"}),
            Some("webfetch_blocked_isolation"),
        ));
    }

    let deadline = tokio::time::Instant::now() + FETCH_TIMEOUT;
    let mut current_url = url.clone();
    let mut redirects = 0usize;

    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok(cancelled_outcome());
        }
        if let Err(err) = validate_target_url(&current_url) {
            return scrub_error_outcome(&err, "webfetch_blocked_url", scrub);
        }

        let resolved = match resolve_and_check(&current_url, &policy, cancel, deadline).await {
            Ok(target) => target,
            Err(err) => return scrub_error_outcome(&err.message, err.category, scrub),
        };

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return scrub_error_outcome("WebFetch timed out", "webfetch_timeout", scrub);
        }

        let client = match build_http_client(&resolved, remaining) {
            Ok(c) => c,
            Err(err) => {
                return scrub_error_outcome(
                    &format!("failed to build HTTP client: {err}"),
                    "webfetch_request_error",
                    scrub,
                );
            }
        };

        let response = match await_with_cancel(
            client.get(current_url.clone()).send(),
            cancel,
            deadline,
        )
        .await
        {
            Ok(resp) => resp,
            Err(WaitErr::Cancelled) => return Ok(cancelled_outcome()),
            Err(WaitErr::TimedOut) => {
                return scrub_error_outcome("WebFetch timed out", "webfetch_timeout", scrub);
            }
            Err(WaitErr::Inner(err)) => {
                let category = if err.is_timeout() {
                    "webfetch_timeout"
                } else {
                    "webfetch_request_error"
                };
                return scrub_error_outcome(
                    &format!("WebFetch request failed: {err}"),
                    category,
                    scrub,
                );
            }
        };

        let status = response.status();
        if is_redirect_status(status) {
            if redirects >= MAX_REDIRECTS {
                return scrub_error_outcome(
                    "WebFetch exceeded maximum redirect hops (5)",
                    "webfetch_too_many_redirects",
                    scrub,
                );
            }
            match redirect_target(&current_url, response.headers()) {
                Ok(next_url) => {
                    current_url = next_url;
                    redirects += 1;
                    continue;
                }
                Err(err) => return scrub_error_outcome(&err, "webfetch_blocked_url", scrub),
            }
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        let (raw_bytes, body_truncated) =
            match read_body_capped(response, cancel, deadline).await {
                Ok(data) => data,
                Err(err) => return scrub_error_outcome(&err.message, err.category, scrub),
            };

        return finalize_outcome(
            status,
            &current_url,
            content_type.as_deref(),
            &raw_bytes,
            body_truncated,
            scrub,
        );
    }
}

async fn resolve_and_check(
    url: &Url,
    policy: &FetchPolicy,
    cancel: &AtomicBool,
    deadline: tokio::time::Instant,
) -> Result<ResolvedTarget, StepError> {
    let port = url
        .port_or_known_default()
        .filter(|&p| p != 0)
        .ok_or_else(|| StepError::new("webfetch_blocked_url", "url port is invalid"))?;
    match url.host() {
        Some(Host::Ipv4(v4)) => {
            if is_blocked_ip(IpAddr::V4(v4)) {
                return Err(StepError::new(
                    "webfetch_blocked_ssrf",
                    format!("blocked SSRF target IP {v4}"),
                ));
            }
            Ok(ResolvedTarget::IpLiteral)
        }
        Some(Host::Ipv6(v6)) => {
            if is_blocked_ip(IpAddr::V6(v6)) {
                return Err(StepError::new(
                    "webfetch_blocked_ssrf",
                    format!("blocked SSRF target IP {v6}"),
                ));
            }
            Ok(ResolvedTarget::IpLiteral)
        }
        Some(Host::Domain(domain)) => {
            #[cfg(test)]
            if let Some(addr) = policy.matches_test_origin(domain, port) {
                return Ok(ResolvedTarget::Domain {
                    domain: domain.to_owned(),
                    addrs: vec![addr],
                });
            }
            let _ = policy;
            let dns_deadline = deadline.min(tokio::time::Instant::now() + DNS_TIMEOUT);
            let addrs_iter = await_with_cancel(
                tokio::net::lookup_host((domain, port)),
                cancel,
                dns_deadline,
            )
            .await
            .map_err(|err| match err {
                WaitErr::Cancelled => StepError::new("webfetch_cancelled", "WebFetch cancelled"),
                WaitErr::TimedOut => StepError::new("webfetch_timeout", "DNS lookup timed out"),
                WaitErr::Inner(io_err) => {
                    StepError::new("webfetch_dns_error", format!("DNS lookup failed: {io_err}"))
                }
            })?;

            let addrs: Vec<SocketAddr> = addrs_iter.collect();
            if addrs.is_empty() {
                return Err(StepError::new(
                    "webfetch_dns_error",
                    "DNS lookup returned no addresses",
                ));
            }
            for addr in &addrs {
                if is_blocked_ip(addr.ip()) {
                    return Err(StepError::new(
                        "webfetch_blocked_ssrf",
                        format!("DNS resolved to blocked IP {}", addr.ip()),
                    ));
                }
            }
            Ok(ResolvedTarget::Domain {
                domain: domain.to_owned(),
                addrs,
            })
        }
        None => Err(StepError::new("webfetch_blocked_url", "url host is missing")),
    }
}

fn build_http_client(
    resolved: &ResolvedTarget,
    timeout: Duration,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .user_agent(USER_AGENT)
        .connect_timeout(timeout.min(DNS_TIMEOUT))
        .timeout(timeout);
    if let ResolvedTarget::Domain { domain, addrs } = resolved {
        builder = builder.resolve_to_addrs(domain, addrs);
    }
    builder.build()
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn redirect_target(current: &Url, headers: &reqwest::header::HeaderMap) -> Result<Url, String> {
    let raw = headers
        .get(LOCATION)
        .ok_or_else(|| "redirect response missing Location header".to_owned())?
        .to_str()
        .map_err(|_| "redirect Location header is not valid UTF-8".to_owned())?;
    if raw.is_empty() || raw.len() > MAX_URL_BYTES || raw.chars().any(char::is_control) {
        return Err("redirect Location header is invalid".to_owned());
    }
    current
        .join(raw)
        .map_err(|_| "redirect Location URL could not be resolved".to_owned())
}

async fn read_body_capped(
    mut response: reqwest::Response,
    cancel: &AtomicBool,
    deadline: tokio::time::Instant,
) -> Result<(Vec<u8>, bool), StepError> {
    let mut buf = Vec::new();
    let mut truncated = false;
    loop {
        let next = await_with_cancel(response.chunk(), cancel, deadline)
            .await
            .map_err(|err| match err {
                WaitErr::Cancelled => StepError::new("webfetch_cancelled", "WebFetch cancelled"),
                WaitErr::TimedOut => StepError::new("webfetch_timeout", "WebFetch timed out"),
                WaitErr::Inner(req_err) => StepError::new(
                    if req_err.is_timeout() {
                        "webfetch_timeout"
                    } else {
                        "webfetch_request_error"
                    },
                    format!("failed reading WebFetch body: {req_err}"),
                ),
            })?;
        let Some(chunk) = next else {
            break;
        };
        let remaining = MAX_BODY_BYTES.saturating_sub(buf.len());
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((buf, truncated))
}

fn finalize_outcome(
    status: StatusCode,
    final_url: &Url,
    content_type: Option<&str>,
    raw_bytes: &[u8],
    body_truncated: bool,
    scrub: ScrubFn<'_>,
) -> Result<ToolOutcome, ()> {
    let processed_bytes: Vec<u8>;
    let input_bytes = if is_html_content_type(content_type) {
        let text = String::from_utf8_lossy(raw_bytes);
        processed_bytes = clean_html_to_text(&text).into_bytes();
        &processed_bytes
    } else {
        raw_bytes
    };

    let cleaned =
        crate::output::clean_bytes_and_scrub(input_bytes, crate::output::MAX_DETAIL_BYTES, scrub)?;
    let scrubbed_url = scrub(final_url.as_str())?;
    let scrubbed_ct = match content_type {
        Some(ct) => Some(scrub(ct)?),
        None => None,
    };

    let is_error = !status.is_success();
    let truncated = body_truncated || cleaned.truncated;
    let status_u16 = status.as_u16();
    let summary = format!("GET {scrubbed_url} ({status_u16})");
    let body = json!({
        "status": status_u16,
        "url": scrubbed_url,
        "content_type": scrubbed_ct,
        "body": cleaned.text,
        "truncated": truncated,
        "binary": cleaned.binary,
    });
    Ok(ToolOutcome {
        is_error,
        summary,
        body,
        detail: Some(cleaned.text),
        failure_category: is_error.then_some("webfetch_http_error"),
    })
}

fn is_html_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    matches!(mime.as_str(), "text/html" | "application/xhtml+xml")
}

fn clean_html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(32 * 1024));
    let bytes = html.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(end) = skip_html_comment(bytes, i) {
                i = end;
                continue;
            }
            if let Some(end) = skip_opaque_block(html, bytes, i) {
                i = end;
                continue;
            }
            let (tag_name, tag_end) = scan_html_tag(html, bytes, i);
            if is_break_tag(&tag_name) && !out.ends_with("\n\n") {
                out.push('\n');
            }
            i = tag_end;
            continue;
        }
        if bytes[i] == b'&' {
            if let Some((decoded, consumed)) = decode_html_entity(&html[i..]) {
                out.push(decoded);
                i += consumed;
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap_or('\u{FFFD}');
        out.push(ch);
        i += ch.len_utf8();
    }

    normalize_whitespace(&out)
}

fn skip_html_comment(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes[start..].starts_with(b"<!--") {
        return None;
    }
    let search_start = start + 4;
    if let Some(pos) = bytes[search_start..].windows(3).position(|w| w == b"-->") {
        Some(search_start + pos + 3)
    } else {
        Some(bytes.len())
    }
}

fn skip_opaque_block(html: &str, bytes: &[u8], start: usize) -> Option<usize> {
    let rest = &html[start..];
    for tag in ["script", "style", "noscript", "svg"] {
        let open_len = 1 + tag.len();
        if rest.len() <= open_len {
            continue;
        }
        let prefix = &bytes[start + 1..start + open_len];
        if !prefix.eq_ignore_ascii_case(tag.as_bytes()) {
            continue;
        }
        let after = bytes[start + open_len];
        if !matches!(after, b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r') {
            continue;
        }
        let (_, open_end) = scan_html_tag(html, bytes, start);
        let close_end = find_closing_tag(bytes, open_end, tag);
        return Some(close_end);
    }
    None
}

fn find_closing_tag(bytes: &[u8], mut pos: usize, tag: &str) -> usize {
    let tag_bytes = tag.as_bytes();
    while pos + 2 + tag_bytes.len() < bytes.len() {
        if bytes[pos] == b'<' && bytes[pos + 1] == b'/' {
            let name_start = pos + 2;
            let name_end = name_start + tag_bytes.len();
            if bytes[name_start..name_end].eq_ignore_ascii_case(tag_bytes) {
                let mut scan = name_end;
                while scan < bytes.len() && bytes[scan].is_ascii_whitespace() {
                    scan += 1;
                }
                if scan < bytes.len() && bytes[scan] == b'>' {
                    return scan + 1;
                }
            }
        }
        pos += 1;
    }
    bytes.len()
}

fn scan_html_tag(html: &str, bytes: &[u8], start: usize) -> (String, usize) {
    let mut name = String::new();
    let mut i = start + 1;
    let mut reading_name = true;
    let mut quote: Option<u8> = None;
    let max_scan = (start + 8192).min(bytes.len());

    while i < max_scan {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            reading_name = false;
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'>' {
            return (name, i + 1);
        }
        if reading_name {
            if b == b'/' && name.is_empty() {
                name.push('/');
            } else if b.is_ascii_alphanumeric() && name.len() < 24 {
                name.push((b as char).to_ascii_lowercase());
            } else {
                reading_name = false;
            }
        }
        i += 1;
    }
    let next = start + html[start..].chars().next().map_or(1, char::len_utf8);
    (String::new(), next)
}

fn is_break_tag(tag: &str) -> bool {
    matches!(
        tag,
        "br" | "hr"
            | "p"
            | "/p"
            | "div"
            | "/div"
            | "li"
            | "/li"
            | "tr"
            | "/tr"
            | "h1"
            | "/h1"
            | "h2"
            | "/h2"
            | "h3"
            | "/h3"
            | "h4"
            | "/h4"
            | "h5"
            | "/h5"
            | "h6"
            | "/h6"
            | "section"
            | "/section"
            | "article"
            | "/article"
            | "blockquote"
            | "/blockquote"
            | "pre"
            | "/pre"
            | "header"
            | "/header"
            | "footer"
            | "/footer"
            | "main"
            | "/main"
            | "table"
            | "/table"
    )
}

fn decode_html_entity(rest: &str) -> Option<(char, usize)> {
    let semi = rest[1..].find(';')?;
    if semi == 0 || semi > 12 {
        return None;
    }
    let entity = &rest[1..1 + semi];
    let ch = match entity {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" | "#39" => '\'',
        "nbsp" => ' ',
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            let cp = u32::from_str_radix(&entity[2..], 16).ok()?;
            char::from_u32(cp).filter(|c| !c.is_control() || *c == '\n')?
        }
        _ if entity.starts_with('#') => {
            let cp = entity[1..].parse::<u32>().ok()?;
            char::from_u32(cp).filter(|c| !c.is_control() || *c == '\n')?
        }
        _ => return None,
    };
    Some((ch, semi + 2))
}

fn normalize_whitespace(raw: &str) -> String {
    let mut lines = Vec::new();
    let mut prev_blank = true;
    for line in raw.lines() {
        let mut collapsed = String::new();
        let mut in_space = false;
        for ch in line.chars() {
            if ch == ' ' || ch == '\t' || ch == '\r' {
                if !collapsed.is_empty() {
                    in_space = true;
                }
            } else {
                if in_space {
                    collapsed.push(' ');
                    in_space = false;
                }
                collapsed.push(ch);
            }
        }
        if collapsed.is_empty() {
            if !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
        } else {
            lines.push(collapsed);
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

enum WaitErr<E> {
    Cancelled,
    TimedOut,
    Inner(E),
}

async fn await_with_cancel<F, T, E>(
    fut: F,
    cancel: &AtomicBool,
    deadline: tokio::time::Instant,
) -> Result<T, WaitErr<E>>
where
    F: Future<Output = Result<T, E>>,
{
    tokio::pin!(fut);
    let mut interval = tokio::time::interval(CANCEL_POLL_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(WaitErr::Cancelled);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(WaitErr::TimedOut);
        }
        tokio::select! {
            biased;
            res = &mut fut => return res.map_err(WaitErr::Inner),
            _ = tokio::time::sleep_until(deadline) => return Err(WaitErr::TimedOut),
            _ = interval.tick() => {}
        }
    }
}

fn cancelled_outcome() -> ToolOutcome {
    ToolOutcome::err(
        "WebFetch cancelled",
        json!({"is_error": true, "error": "cancelled"}),
        Some("webfetch_cancelled"),
    )
}

fn scrub_error_outcome(
    message: &str,
    category: &'static str,
    scrub: ScrubFn<'_>,
) -> Result<ToolOutcome, ()> {
    let safe_message = scrub(message)?;
    Ok(ToolOutcome::err(
        safe_message.clone(),
        json!({"is_error": true, "error": safe_message}),
        Some(category),
    ))
}

#[allow(dead_code)]
fn _assert_send<'a>(
    url: &'a Url,
    profile: Profile,
    cancel: &'a AtomicBool,
    scrub: ScrubFn<'a>,
) -> BoxFuture<'a, Result<ToolOutcome, ()>> {
    Box::pin(execute_webfetch(url, profile, cancel, scrub))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn args(url: &str) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("url".into(), json!(url));
        map
    }

    fn identity_scrub(text: &str) -> Result<String, ()> {
        Ok(text.to_owned())
    }

    #[test]
    fn parse_and_validate_url_enforces_scheme_userinfo_host_and_bounds() {
        assert!(parse_and_validate_url(&args("https://example.com/path?a=1")).is_ok());
        assert!(parse_and_validate_url(&args("http://example.com")).is_ok());

        for bad in [
            "",
            "file:///etc/passwd",
            "ftp://example.com/file",
            "javascript:alert(1)",
            "https://user@example.com/",
            "https://:pass@example.com/",
            "https://user:pass@example.com/",
            "http://localhost/admin",
            "http://LOCALHOST./admin",
            "http://api.localhost/v1",
            "http://printer.local/",
            "http://metadata.google.internal/",
            "https://example.com/\nX-Header: 1",
            "https://example.com/\0null",
            " https://example.com/",
        ] {
            assert!(parse_and_validate_url(&args(bad)).is_err(), "expected reject: {bad:?}");
        }

        let too_long = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert!(parse_and_validate_url(&args(&too_long)).is_err());

        let mut extra = args("https://example.com/");
        extra.insert("headers".into(), json!({"X-Test": "1"}));
        assert!(parse_and_validate_url(&extra).is_err());
    }

    #[test]
    fn is_blocked_ip_covers_ipv4_ipv6_and_ipv4_mapped_ssrf_ranges() {
        let blocked_v4 = [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.254",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.254",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.254",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
        ];
        for ip in blocked_v4 {
            assert!(is_blocked_ip(ip.parse().unwrap()), "expected blocked IPv4 {ip}");
        }

        let allowed_v4 = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "198.17.255.255",
            "198.20.0.1",
        ];
        for ip in allowed_v4 {
            assert!(!is_blocked_ip(ip.parse().unwrap()), "expected allowed IPv4 {ip}");
        }

        let blocked_v6 = [
            "::1",
            "::",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "2002:7f00:0001::1",
            "2001::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:172.16.0.1",
            "::ffff:192.168.1.1",
            "::ffff:100.64.0.1",
            "::ffff:0.0.0.0",
            "::127.0.0.1",
            "64:ff9b::127.0.0.1",
        ];
        for ip in blocked_v6 {
            assert!(is_blocked_ip(ip.parse().unwrap()), "expected blocked IPv6 {ip}");
        }

        let allowed_v6 = [
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "::ffff:8.8.8.8",
            "::ffff:93.184.216.34",
        ];
        for ip in allowed_v6 {
            assert!(!is_blocked_ip(ip.parse().unwrap()), "expected allowed IPv6 {ip}");
        }
    }

    #[tokio::test]
    async fn execute_webfetch_blocks_offline_and_hardened_profiles() {
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let url = Url::parse("https://example.com/").unwrap();
        let cancel = AtomicBool::new(false);

        for profile in [Profile::DockerOffline, Profile::DockerHardened] {
            let outcome = execute_webfetch(&url, profile, &cancel, &identity_scrub)
                .await
                .unwrap();
            assert!(outcome.is_error);
            assert_eq!(outcome.failure_category, Some("webfetch_blocked_isolation"));
        }

        // Tampered/missing session manifest fails closed even on Profile::Native
        let prev = std::env::var_os(doxa_isolation::SESSION_MANIFEST);
        std::env::set_var(doxa_isolation::SESSION_MANIFEST, "/nonexistent/manifest.json");
        let tampered = execute_webfetch(&url, Profile::Native, &cancel, &identity_scrub)
            .await
            .unwrap();
        match prev {
            Some(v) => std::env::set_var(doxa_isolation::SESSION_MANIFEST, v),
            None => std::env::remove_var(doxa_isolation::SESSION_MANIFEST),
        }
        assert!(tampered.is_error);
        assert_eq!(tampered.failure_category, Some("webfetch_blocked_isolation"));
    }

    #[tokio::test]
    async fn resolve_and_check_blocks_ipv6_loopback_mapped_and_metadata() {
        let cancel = AtomicBool::new(false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let policy = FetchPolicy::production();

        for raw in [
            "http://127.0.0.1:8080/",
            "http://[::1]:8080/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.169.254]/latest/meta-data/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/",
            "http://192.168.1.1/",
        ] {
            let url = Url::parse(raw).unwrap();
            let err = resolve_and_check(&url, &policy, &cancel, deadline)
                .await
                .unwrap_err();
            assert_eq!(err.category, "webfetch_blocked_ssrf", "expected ssrf block for {raw}");
        }
    }

    #[tokio::test]
    async fn execute_webfetch_blocks_loopback_ip_without_connecting() {
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let server = tokio::spawn(async move {
            while let Ok((_sock, _)) = listener.accept().await {
                hits_clone.fetch_add(1, Ordering::SeqCst);
            }
        });

        let url = Url::parse(&format!("http://127.0.0.1:{}/secret", addr.port())).unwrap();
        let cancel = AtomicBool::new(false);
        let outcome = execute_webfetch(&url, Profile::Native, &cancel, &identity_scrub)
            .await
            .unwrap();
        assert!(outcome.is_error);
        assert_eq!(outcome.failure_category, Some("webfetch_blocked_ssrf"));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        server.abort();
    }

    async fn spawn_http_mock(
        handler: impl Fn(String) -> Vec<u8> + Send + Sync + 'static,
    ) -> (SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let handler = Arc::new(handler);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let resp = handler(req);
                    let _ = stream.write_all(&resp).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (addr, hits, handle)
    }

    fn request_path(req: &str) -> &str {
        req.lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/")
    }

    #[tokio::test]
    async fn mock_fetch_cleans_html_follows_relative_redirects_and_scrubs() {
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (addr, hits, server) = spawn_http_mock(|req| {
            let lower = req.to_ascii_lowercase();
            assert!(
                lower.contains(&format!("user-agent: {}", USER_AGENT.to_ascii_lowercase())),
                "unexpected headers: {req}"
            );
            let path = request_path(&req);
            if path == "/start" {
                b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                let body = "<html><head><script>bad()</script><style>p{}</style></head><body><h1>Title</h1><p>Hello &amp; SECRET</p></body></html>";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .into_bytes()
            }
        })
        .await;

        let url = Url::parse(&format!("http://mock.example:{}/start", addr.port())).unwrap();
        let cancel = AtomicBool::new(false);
        let scrub = |s: &str| Ok(s.replace("SECRET", "***"));
        let outcome = execute_webfetch_for_test(
            &url,
            Profile::DockerOpen,
            &cancel,
            &scrub,
            Some(("mock.example".into(), addr.port(), addr)),
        )
        .await
        .unwrap();

        assert!(!outcome.is_error, "{outcome:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(outcome.body["status"], 200);
        assert_eq!(
            outcome.body["url"],
            format!("http://mock.example:{}/final", addr.port())
        );
        let text = outcome.body["body"].as_str().unwrap();
        assert!(!text.contains("bad()"));
        assert!(!text.contains("SECRET"));
        assert!(text.contains("Title"));
        assert!(text.contains("Hello & ***"));
        server.abort();
    }

    #[tokio::test]
    async fn mock_redirect_to_loopback_and_localhost_is_blocked() {
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (secret_addr, secret_hits, secret_server) = spawn_http_mock(|_| {
            b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nSECRET".to_vec()
        })
        .await;

        for location in [
            format!("http://127.0.0.1:{}/steal", secret_addr.port()),
            format!("http://localhost:{}/steal", secret_addr.port()),
            "http://169.254.169.254/latest/meta-data/".to_owned(),
            "file:///etc/passwd".to_owned(),
        ] {
            let loc = location.clone();
            let (addr, _hits, server) = spawn_http_mock(move |_| {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes()
            })
            .await;

            let url = Url::parse(&format!("http://mock.example:{}/", addr.port())).unwrap();
            let cancel = AtomicBool::new(false);
            let outcome = execute_webfetch_for_test(
                &url,
                Profile::Native,
                &cancel,
                &identity_scrub,
                Some(("mock.example".into(), addr.port(), addr)),
            )
            .await
            .unwrap();
            assert!(outcome.is_error, "expected redirect block for {location}");
            assert!(
                matches!(
                    outcome.failure_category,
                    Some("webfetch_blocked_ssrf" | "webfetch_blocked_url")
                ),
                "unexpected category {:?} for {location}",
                outcome.failure_category
            );
            server.abort();
        }
        assert_eq!(secret_hits.load(Ordering::SeqCst), 0);
        secret_server.abort();
    }

    #[tokio::test]
    async fn mock_enforces_redirect_limit_body_cap_and_fail_closed_scrub() {
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 6 redirects exceeds MAX_REDIRECTS (5)
        let (redir_addr, _, redir_server) = spawn_http_mock(|req| {
            let hop: usize = request_path(&req)
                .trim_start_matches('/')
                .parse()
                .unwrap_or(0);
            format!(
                "HTTP/1.1 302 Found\r\nLocation: /{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                hop + 1
            )
            .into_bytes()
        })
        .await;
        let url = Url::parse(&format!("http://mock.example:{}/0", redir_addr.port())).unwrap();
        let cancel = AtomicBool::new(false);
        let outcome = execute_webfetch_for_test(
            &url,
            Profile::Native,
            &cancel,
            &identity_scrub,
            Some(("mock.example".into(), redir_addr.port(), redir_addr)),
        )
        .await
        .unwrap();
        assert_eq!(outcome.failure_category, Some("webfetch_too_many_redirects"));
        redir_server.abort();

        // Body cap at 512 KiB and scrub failure -> Err(())
        let (big_addr, _, big_server) = spawn_http_mock(|_| {
            let body = "a".repeat(MAX_BODY_BYTES + 1024);
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .into_bytes()
        })
        .await;
        let big_url = Url::parse(&format!("http://mock.example:{}/", big_addr.port())).unwrap();
        let outcome = execute_webfetch_for_test(
            &big_url,
            Profile::Native,
            &cancel,
            &identity_scrub,
            Some(("mock.example".into(), big_addr.port(), big_addr)),
        )
        .await
        .unwrap();
        assert_eq!(outcome.body["truncated"], true);
        assert_eq!(outcome.body["body"].as_str().unwrap().len(), MAX_BODY_BYTES);

        let failing_scrub = |_: &str| Err(());
        let aborted = execute_webfetch_for_test(
            &big_url,
            Profile::Native,
            &cancel,
            &failing_scrub,
            Some(("mock.example".into(), big_addr.port(), big_addr)),
        )
        .await;
        assert!(aborted.is_err());

        cancel.store(true, Ordering::Release);
        let cancelled = execute_webfetch_for_test(
            &big_url,
            Profile::Native,
            &cancel,
            &identity_scrub,
            Some(("mock.example".into(), big_addr.port(), big_addr)),
        )
        .await
        .unwrap();
        assert_eq!(cancelled.failure_category, Some("webfetch_cancelled"));
        big_server.abort();
    }

    #[tokio::test]
    async fn mock_fetch_omits_cookies_and_marks_http_errors_with_scrub() {
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (addr, _, server) = spawn_http_mock(|req| {
            let path = request_path(&req);
            if path == "/login" {
                b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /check\r\nSet-Cookie: session=abc\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                let has_cookie = req.to_ascii_lowercase().contains("\ncookie:");
                let body = format!("cookie={has_cookie} SECRET");
                format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .into_bytes()
            }
        })
        .await;

        let url = Url::parse(&format!("http://mock.example:{}/login", addr.port())).unwrap();
        let cancel = AtomicBool::new(false);
        let scrub = |s: &str| Ok(s.replace("SECRET", "***"));
        let outcome = execute_webfetch_for_test(
            &url,
            Profile::Native,
            &cancel,
            &scrub,
            Some(("mock.example".into(), addr.port(), addr)),
        )
        .await
        .unwrap();

        assert!(outcome.is_error);
        assert_eq!(outcome.failure_category, Some("webfetch_http_error"));
        assert_eq!(outcome.body["status"], 404);
        assert_eq!(outcome.body["body"], "cookie=false ***");
        server.abort();
    }
}
