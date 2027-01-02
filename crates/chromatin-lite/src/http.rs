use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use url::Url;

#[derive(Debug, Clone)]
pub struct FetchError {
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

impl FetchError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

#[derive(Debug, Clone)]
pub struct FetchConfig {
    pub timeout_ms: u64,
    pub max_redirects: usize,
    pub max_wire_bytes: usize,
    pub max_decompressed_bytes: usize,
    pub allow_private_network: bool,
    pub proxy: Option<String>,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 10_000,
            max_redirects: 5,
            max_wire_bytes: 2 * 1024 * 1024,
            max_decompressed_bytes: 4 * 1024 * 1024,
            allow_private_network: false,
            proxy: None,
        }
    }
}

#[derive(Debug, Clone)]
struct StoredCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    secure: bool,
    http_only: bool,
    host_only: bool,
}

#[derive(Debug, Default)]
pub struct CookieJar {
    cookies: Vec<StoredCookie>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn store_from(&mut self, url: &Url, set_cookies: &[String]) {
        self.store_from_with(url, set_cookies, true);
    }

    fn store_from_with(&mut self, url: &Url, set_cookies: &[String], allow_http_only: bool) {
        let host = url.host_str().unwrap_or("").to_lowercase();
        let host_is_ip = host.parse::<IpAddr>().is_ok();
        let default_path = default_cookie_path(url);
        for raw in set_cookies {
            let mut parts = raw.split(';');
            let Some(pair) = parts.next() else { continue };
            let Some((name, value)) = pair.split_once('=') else { continue };
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            let mut domain = host.clone();
            let mut host_only = true;
            let mut path = default_path.clone();
            let mut secure = false;
            let mut http_only = false;
            let mut domain_invalid = false;
            for attribute in parts {
                let attr = attribute.trim();
                if let Some((key, val)) = attr.split_once('=') {
                    match key.trim().to_lowercase().as_str() {
                        "domain" => {
                            let candidate = val.trim().trim_start_matches('.').to_lowercase();
                            let matches_host = !candidate.is_empty()
                                && if host_is_ip {
                                    candidate == host
                                } else {
                                    host == candidate || host.ends_with(&format!(".{candidate}"))
                                };
                            if matches_host {
                                domain = candidate;
                                host_only = false;
                            } else {
                                domain_invalid = true;
                            }
                        }
                        "path" => {
                            let candidate = val.trim();
                            if candidate.starts_with('/') {
                                path = candidate.to_string();
                            }
                        }
                        _ => {}
                    }
                } else {
                    let lower = attr.to_ascii_lowercase();
                    if lower == "secure" {
                        secure = true;
                    } else if lower == "httponly" && allow_http_only {
                        http_only = true;
                    }
                }
            }
            if domain_invalid {
                continue;
            }
            if !allow_http_only
                && self
                    .cookies
                    .iter()
                    .any(|cookie| cookie.http_only && cookie.name == name && cookie.domain == domain && cookie.path == path)
            {
                continue;
            }
            self.cookies.retain(|cookie| {
                !(cookie.name == name && cookie.domain == domain && cookie.path == path)
            });
            self.cookies.push(StoredCookie {
                name: name.to_string(),
                value: value.trim().to_string(),
                domain,
                path,
                secure,
                http_only,
                host_only,
            });
        }
    }

    fn domain_matches(host: &str, cookie: &StoredCookie) -> bool {
        if cookie.host_only {
            host == cookie.domain
        } else {
            host == cookie.domain || host.ends_with(&format!(".{}", cookie.domain))
        }
    }

    fn path_matches(cookie_path: &str, request_path: &str) -> bool {
        if cookie_path == "/" {
            return true;
        }
        if request_path == cookie_path {
            return true;
        }
        if cookie_path.ends_with('/') {
            request_path.starts_with(cookie_path)
        } else {
            request_path.starts_with(&format!("{cookie_path}/"))
        }
    }

    pub fn header_for(&self, url: &Url) -> Option<String> {
        let host = url.host_str()?.to_lowercase();
        let path = url.path();
        let secure = url.scheme() == "https";
        let values: Vec<String> = self
            .cookies
            .iter()
            .filter(|cookie| {
                (secure || !cookie.secure)
                    && Self::domain_matches(&host, cookie)
                    && Self::path_matches(&cookie.path, path)
            })
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect();
        if values.is_empty() {
            None
        } else {
            Some(values.join("; "))
        }
    }

    pub fn document_cookie(&self, url: &Url) -> String {
        let host = url.host_str().unwrap_or("").to_lowercase();
        let path = url.path();
        let secure = url.scheme() == "https";
        let visible: Vec<String> = self
            .cookies
            .iter()
            .filter(|cookie| {
                !cookie.http_only
                    && (secure || !cookie.secure)
                    && Self::domain_matches(&host, cookie)
                    && Self::path_matches(&cookie.path, path)
            })
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect();
        visible.join("; ")
    }

    pub fn set_document_cookie(&mut self, url: &Url, value: &str) {
        self.store_from_with(url, &[value.to_string()], false);
    }

    pub fn all(&self) -> Vec<Value> {
        self.cookies
            .iter()
            .map(|cookie| {
                json!({
                    "name": cookie.name,
                    "value": cookie.value,
                    "domain": cookie.domain,
                    "path": cookie.path,
                    "secure": cookie.secure,
                "httpOnly": cookie.http_only,
                "hostOnly": cookie.host_only,
                })
            })
            .collect()
    }
}

fn default_cookie_path(url: &Url) -> String {
    let path = url.path();
    match path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(index) => path[..index].to_string(),
    }
}

pub fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => disallowed_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return disallowed_v4(v4);
            }
            let segments = v6.segments();
            if segments[0..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
                let embedded = Ipv4Addr::new(
                    (segments[6] >> 8) as u8,
                    segments[6] as u8,
                    (segments[7] >> 8) as u8,
                    segments[7] as u8,
                );
                return disallowed_v4(embedded);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segments[0] & 0xfe00) == 0xfc00
                || (segments[0] & 0xffc0) == 0xfe80
                || segments[0] == 0x2001 && segments[1] == 0x0db8
                || segments[0] == 0x0100 && segments[1] == 0 && segments[2] == 0 && segments[3] == 0
        }
    }
}

fn disallowed_v4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_multicast()
        || v4.is_broadcast()
        || a == 0
        || (a == 100 && (b & 0xc0) == 64)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 240
}

pub fn resolve_validated<F>(
    netloc: &str,
    allow_private_network: bool,
    resolver: F,
) -> std::io::Result<Vec<SocketAddr>>
where
    F: FnOnce(&str) -> std::io::Result<Vec<SocketAddr>>,
{
    let addrs = resolver(netloc)?;
    match validate_addresses(&addrs, allow_private_network) {
        Ok(()) => Ok(addrs),
        Err(err) => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("ssrf_blocked: {}", err.message),
        )),
    }
}

pub fn validate_addresses(addrs: &[SocketAddr], allow_private_network: bool) -> Result<(), FetchError> {
    if addrs.is_empty() {
        return Err(FetchError::new("dns_error", "No resolved addresses."));
    }
    if !allow_private_network {
        for addr in addrs {
            if is_disallowed_ip(addr.ip()) {
                return Err(FetchError::new(
                    "ssrf_blocked",
                    format!("Refusing request to private or local address {}", addr.ip()),
                )
                .with_details(json!({ "address": addr.ip().to_string() })));
            }
        }
    }
    Ok(())
}

pub fn validate_url(url: &Url, config: &FetchConfig) -> Result<(), FetchError> {
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(FetchError::new("invalid_url", format!("Unsupported scheme: {}", url.scheme())));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::new("invalid_url", "URLs with credentials are not allowed."));
    }
    let host = url
        .host_str()
        .ok_or_else(|| FetchError::new("invalid_url", "URL host is required."))?;
    let port = url.port_or_known_default().unwrap_or(80);
    let addrs: Vec<SocketAddr> = match url.host() {
        Some(url::Host::Ipv4(ip)) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
        Some(url::Host::Ipv6(ip)) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
        Some(url::Host::Domain(domain)) => (domain, port)
            .to_socket_addrs()
            .map_err(|err| FetchError::new("dns_error", format!("Could not resolve {host}: {err}")))?
            .collect(),
        None => return Err(FetchError::new("invalid_url", "URL host is required.")),
    };
    if let Err(err) = validate_addresses(&addrs, config.allow_private_network) {
        let details = err.details.clone().unwrap_or(Value::Null);
        return Err(err.with_details(json!({ "host": host, "address": details })));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct FetchResponse {
    pub status: u16,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub set_cookies: Vec<String>,
    pub body: Vec<u8>,
    pub redirects: Vec<String>,
}

impl FetchResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

pub struct HttpClient {
    pub config: FetchConfig,
    pub cookies: CookieJar,
    pub redirect_origin_lock: Option<String>,
}

impl HttpClient {
    pub fn new(config: FetchConfig) -> Self {
        Self {
            config,
            cookies: CookieJar::new(),
            redirect_origin_lock: None,
        }
    }

    fn build_agent(&self) -> Result<ureq::Agent, FetchError> {
        let allow_private = self.config.allow_private_network;
        let resolver = move |netloc: &str| -> std::io::Result<Vec<SocketAddr>> {
            resolve_validated(netloc, allow_private, |host| {
                Ok(host.to_socket_addrs()?.collect())
            })
        };
        let mut builder = ureq::AgentBuilder::new()
            .timeout(Duration::from_millis(self.config.timeout_ms))
            .resolver(resolver)
            .redirects(0);
        if let Some(proxy) = &self.config.proxy {
            let parsed = ureq::Proxy::new(proxy)
                .map_err(|err| FetchError::new("proxy_error", format!("Invalid proxy: {err}")))?;
            builder = builder.proxy(parsed);
        }
        Ok(builder.build())
    }

    pub fn fetch(&mut self, input: &str) -> Result<FetchResponse, FetchError> {
        self.request("GET", input, &[], None, true, true)
    }

    pub fn request(
        &mut self,
        method: &str,
        input: &str,
        extra_headers: &[(String, String)],
        body: Option<&[u8]>,
        send_cookies: bool,
        store_cookies: bool,
    ) -> Result<FetchResponse, FetchError> {
        let mut current = Url::parse(input)
            .map_err(|err| FetchError::new("invalid_url", format!("Invalid URL: {err}")))?;
        let agent = self.build_agent()?;
        let mut redirects = Vec::new();
        let mut current_method = method.to_ascii_uppercase();
        let mut current_body = body.map(|value| value.to_vec());
        for _ in 0..=self.config.max_redirects {
            if let Some(allowed) = &self.redirect_origin_lock {
                if current.origin().ascii_serialization() != *allowed {
                    return Err(FetchError::new("redirect_blocked", "Cross-origin redirect blocked."));
                }
            }
            validate_url(&current, &self.config)?;
            let mut request = agent.request(&current_method, current.as_str());
            let mut has_user_agent = false;
            for (name, value) in extra_headers {
                if name.eq_ignore_ascii_case("host") || name.eq_ignore_ascii_case("content-length") {
                    continue;
                }
                if name.eq_ignore_ascii_case("user-agent") {
                    has_user_agent = true;
                }
                request = request.set(name, value);
            }
            if !has_user_agent {
                request = request.set("User-Agent", "ChromatinLite/0.0.0");
            }
            if send_cookies {
                if let Some(cookie) = self.cookies.header_for(&current) {
                    request = request.set("Cookie", &cookie);
                }
            }
            let request_started = Instant::now();
            let response = match &current_body {
                Some(bytes) if current_method != "GET" && current_method != "HEAD" => request.send_bytes(bytes),
                _ => request.call(),
            };
            let response = match response {
                Ok(response) => response,
                Err(ureq::Error::Status(_, response)) => response,
                Err(ureq::Error::Transport(transport)) => {
                    let message = transport.to_string();
                    let lower = message.to_lowercase();
                    let timed_out = lower.contains("timed out")
                        || lower.contains("timeout")
                        || lower.contains("would block")
                        || request_started.elapsed() + Duration::from_millis(15)
                            >= Duration::from_millis(self.config.timeout_ms);
                    let code = if lower.contains("ssrf_blocked") {
                        "ssrf_blocked"
                    } else if timed_out {
                        "timeout"
                    } else {
                        "transport_error"
                    };
                    return Err(FetchError::new(code, message));
                }
            };
            let status = response.status();
            let headers: HashMap<String, String> = response
                .headers_names()
                .into_iter()
                .filter_map(|name| response.header(&name).map(|value| (name.to_lowercase(), value.to_string())))
                .collect();
            let set_cookies: Vec<String> = response.all("set-cookie").into_iter().map(str::to_string).collect();
            if store_cookies {
                self.cookies.store_from(&current, &set_cookies);
            }
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let Some(location) = headers.get("location") else {
                    return Err(FetchError::new("bad_redirect", "Redirect response without Location."));
                };
                let next = current
                    .join(location)
                    .map_err(|err| FetchError::new("bad_redirect", format!("Invalid redirect target: {err}")))?;
                redirects.push(next.to_string());
                if redirects.len() > self.config.max_redirects {
                    return Err(FetchError::new("too_many_redirects", "Redirect limit exceeded."));
                }
                if status == 303 || ((status == 301 || status == 302) && current_method == "POST") {
                    current_method = "GET".to_string();
                    current_body = None;
                }
                current = next;
                continue;
            }
            let mut wire = Vec::new();
            response
                .into_reader()
                .take((self.config.max_wire_bytes + 1) as u64)
                .read_to_end(&mut wire)
                .map_err(|err| FetchError::new("read_error", err.to_string()))?;
            if wire.len() > self.config.max_wire_bytes {
                return Err(FetchError::new(
                    "body_too_large",
                    format!("Response body exceeds cap of {} bytes.", self.config.max_wire_bytes),
                ));
            }
            let encoding = headers
                .get("content-encoding")
                .map(|value| value.trim().to_lowercase())
                .unwrap_or_default();
            let body = match encoding.as_str() {
                "" | "identity" => wire,
                "gzip" | "x-gzip" => {
                    let mut decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(wire));
                    read_capped(&mut decoder, self.config.max_decompressed_bytes)?
                }
                "br" => {
                    let mut decoder = brotli::Decompressor::new(std::io::Cursor::new(wire), 4096);
                    read_capped(&mut decoder, self.config.max_decompressed_bytes)?
                }
                other => {
                    return Err(FetchError::new(
                        "unsupported_encoding",
                        format!("Unsupported Content-Encoding: {other}"),
                    ));
                }
            };
            return Ok(FetchResponse {
                status,
                url: current.to_string(),
                headers,
                set_cookies,
                body,
                redirects,
            });
        }
        Err(FetchError::new("too_many_redirects", "Redirect limit exceeded."))
    }
}

fn read_capped(reader: &mut dyn Read, limit: usize) -> Result<Vec<u8>, FetchError> {
    let mut output = Vec::new();
    reader
        .take((limit + 1) as u64)
        .read_to_end(&mut output)
        .map_err(|err| FetchError::new("decompression_error", err.to_string()))?;
    if output.len() > limit {
        return Err(FetchError::new(
            "decompression_bomb",
            format!("Decompressed body exceeds cap of {limit} bytes."),
        ));
    }
    Ok(output)
}

pub fn fetch(input: &str, config: FetchConfig) -> Result<FetchResponse, FetchError> {
    HttpClient::new(config).fetch(input)
}
