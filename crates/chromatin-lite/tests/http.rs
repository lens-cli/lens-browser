use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener};
use std::thread;
use std::time::Duration;

use chromatin_lite::http::{FetchConfig, HttpClient, is_disallowed_ip};

fn serve<F>(handler: F) -> u16
where
    F: Fn(&str, &str) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 8192];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let raw = String::from_utf8_lossy(&buffer[..read]).to_string();
            let mut lines = raw.lines();
            let request_line = lines.next().unwrap_or("");
            let path = request_line.split_whitespace().nth(1).unwrap_or("/").to_string();
            let cookie = raw
                .lines()
                .find(|line| line.to_lowercase().starts_with("cookie:"))
                .map(|line| line.split_once(':').map(|(_, v)| v.trim().to_string()).unwrap_or_default())
                .unwrap_or_default();
            let (status, headers, body) = handler(&path, &cookie);
            let reason = match status {
                200 => "OK",
                302 => "Found",
                404 => "Not Found",
                _ => "Status",
            };
            let mut response = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
            for (name, value) in headers {
                response.push_str(&format!("{name}: {value}\r\n"));
            }
            response.push_str("\r\n");
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    port
}

fn local_config() -> FetchConfig {
    FetchConfig {
        allow_private_network: true,
        timeout_ms: 2000,
        ..Default::default()
    }
}

#[test]
fn redirects_and_cookies_round_trip() {
    let port = serve(|path, cookie| match path {
        "/start" => (
            302,
            vec![
                ("Location".to_string(), "/next".to_string()),
                ("Set-Cookie".to_string(), "sid=abc; Path=/; HttpOnly".to_string()),
            ],
            Vec::new(),
        ),
        "/next" => (200, vec![], format!("NEXT|cookie={cookie}").into_bytes()),
        _ => (404, vec![], b"missing".to_vec()),
    });
    let mut client = HttpClient::new(local_config());
    let response = client.fetch(&format!("http://127.0.0.1:{port}/start")).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.redirects.len(), 1);
    assert!(response.text().contains("NEXT|cookie=sid=abc"), "body: {}", response.text());
    let stored = client.cookies.all();
    assert!(stored.iter().any(|cookie| cookie["name"] == "sid" && cookie["value"] == "abc"));
}

#[test]
fn decodes_gzip_and_brotli_bodies() {
    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }
    fn brotli(data: &[u8]) -> Vec<u8> {
        let mut output = Vec::new();
        {
            let mut writer = brotli::CompressorWriter::new(&mut output, 4096, 5, 22);
            writer.write_all(data).unwrap();
        }
        output
    }
    let gz = gzip(b"GZIP_CONTENT");
    let br = brotli(b"BROTLI_CONTENT");
    let gz_clone = gz.clone();
    let br_clone = br.clone();
    let port = serve(move |path, _| match path {
        "/gzip" => (200, vec![("Content-Encoding".to_string(), "gzip".to_string())], gz_clone.clone()),
        "/br" => (200, vec![("Content-Encoding".to_string(), "br".to_string())], br_clone.clone()),
        _ => (404, vec![], b"missing".to_vec()),
    });
    let mut client = HttpClient::new(local_config());
    let gz_response = client.fetch(&format!("http://127.0.0.1:{port}/gzip")).unwrap();
    assert_eq!(gz_response.text(), "GZIP_CONTENT");
    let br_response = client.fetch(&format!("http://127.0.0.1:{port}/br")).unwrap();
    assert_eq!(br_response.text(), "BROTLI_CONTENT");
}

#[test]
fn timeouts_report_clear_error() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer);
            thread::sleep(Duration::from_millis(500));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    let config = FetchConfig {
        allow_private_network: true,
        timeout_ms: 100,
        ..Default::default()
    };
    let err = HttpClient::new(config)
        .fetch(&format!("http://127.0.0.1:{port}/slow"))
        .unwrap_err();
    assert_eq!(err.code, "timeout");
}

#[test]
fn ssrf_guard_blocks_private_targets_by_default() {
    for ip in ["127.0.0.1", "10.0.0.1", "192.168.1.5", "169.254.169.254", "::1", "fd00::1", "fe80::1"] {
        assert!(is_disallowed_ip(ip.parse::<IpAddr>().unwrap()), "{ip} should be blocked");
    }
    assert!(!is_disallowed_ip("8.8.8.8".parse::<IpAddr>().unwrap()));

    let port = serve(|_, _| (200, vec![], b"ok".to_vec()));
    let err = HttpClient::new(FetchConfig::default())
        .fetch(&format!("http://127.0.0.1:{port}/"))
        .unwrap_err();
    assert_eq!(err.code, "ssrf_blocked");
    let ok = HttpClient::new(local_config())
        .fetch(&format!("http://127.0.0.1:{port}/"))
        .unwrap();
    assert_eq!(ok.status, 200);
}

#[test]
fn body_and_decompression_caps_are_enforced() {
    let big = vec![b'A'; 100_000];
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&big).unwrap();
    let bomb = encoder.finish().unwrap();
    let bomb_clone = bomb.clone();
    let port = serve(move |path, _| match path {
        "/large" => (200, vec![], vec![b'B'; 5000]),
        "/bomb" => (200, vec![("Content-Encoding".to_string(), "gzip".to_string())], bomb_clone.clone()),
        _ => (404, vec![], b"missing".to_vec()),
    });

    let wire_cap = FetchConfig {
        allow_private_network: true,
        max_wire_bytes: 100,
        ..Default::default()
    };
    let err = HttpClient::new(wire_cap)
        .fetch(&format!("http://127.0.0.1:{port}/large"))
        .unwrap_err();
    assert_eq!(err.code, "body_too_large");

    let decompression_cap = FetchConfig {
        allow_private_network: true,
        max_decompressed_bytes: 1000,
        ..Default::default()
    };
    let err = HttpClient::new(decompression_cap)
        .fetch(&format!("http://127.0.0.1:{port}/bomb"))
        .unwrap_err();
    assert_eq!(err.code, "decompression_bomb");
}

#[test]
fn ssrf_address_validation_rejects_mixed_and_private_ranges() {
    use chromatin_lite::http::validate_addresses;
    use std::net::SocketAddr;
    let public: SocketAddr = "8.8.8.8:80".parse().unwrap();
    let private: SocketAddr = "10.0.0.1:80".parse().unwrap();
    assert!(validate_addresses(&[public], false).is_ok());
    let err = validate_addresses(&[public, private], false).unwrap_err();
    assert_eq!(err.code, "ssrf_blocked");
    assert!(validate_addresses(&[public, private], true).is_ok());
    assert_eq!(validate_addresses(&[], true).unwrap_err().code, "dns_error");
}

#[test]
fn proxy_routes_requests_through_configured_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let seen_clone = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).unwrap_or(0);
            *seen_clone.lock().unwrap() = String::from_utf8_lossy(&buffer[..read]).lines().next().unwrap_or("").to_string();
            let body = "PROXY_OK";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let config = FetchConfig {
        allow_private_network: true,
        timeout_ms: 2000,
        proxy: Some(format!("http://127.0.0.1:{proxy_port}")),
        ..Default::default()
    };
    let response = HttpClient::new(config)
        .fetch("http://127.0.0.1:1/via-proxy")
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.text(), "PROXY_OK");
    assert!(
        seen.lock().unwrap().contains("http://127.0.0.1:1/via-proxy"),
        "proxy did not receive absolute URL: {}",
        seen.lock().unwrap()
    );
}

#[test]
fn redirect_chain_handles_relative_and_absolute_hops() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let raw = String::from_utf8_lossy(&buffer[..read]).to_string();
            let path = raw.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/").to_string();
            let (status, location, body): (u16, Option<String>, &[u8]) = match path.as_str() {
                "/a" => (302, Some("/b".to_string()), b""),
                "/b" => (301, Some(format!("http://127.0.0.1:{port}/c")), b""),
                "/c" => (200, None, b"FINAL_HOP"),
                _ => (404, None, b"missing"),
            };
            let mut response = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
            if let Some(location) = location {
                response.push_str(&format!("Location: {location}\r\n"));
            }
            response.push_str("\r\n");
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    let response = HttpClient::new(local_config())
        .fetch(&format!("http://127.0.0.1:{port}/a"))
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.text(), "FINAL_HOP");
    assert_eq!(response.redirects.len(), 2);
}

#[test]
fn resolve_validated_blocks_dns_rebinding_on_connect_lookup() {
    use chromatin_lite::http::resolve_validated;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let public: SocketAddr = "93.184.216.34:80".parse().unwrap();
    let private: SocketAddr = "127.0.0.1:80".parse().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let scripted = calls.clone();
    let first = resolve_validated("rebind.test:80", false, |_| {
        scripted.fetch_add(1, Ordering::SeqCst);
        Ok(vec![public])
    })
    .unwrap();
    assert_eq!(first, vec![public]);
    let second = resolve_validated("rebind.test:80", false, |_| {
        scripted.fetch_add(1, Ordering::SeqCst);
        Ok(vec![private])
    })
    .unwrap_err();
    assert_eq!(second.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(second.to_string().contains("ssrf_blocked"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn proxy_host_resolution_obeys_ssrf_policy() {
    let port = serve(|_, _| (200, vec![], b"proxy".to_vec()));
    let config = FetchConfig {
        allow_private_network: false,
        timeout_ms: 1500,
        proxy: Some(format!("http://127.0.0.1:{port}")),
        ..Default::default()
    };
    let err = HttpClient::new(config)
        .fetch("http://93.184.216.34/")
        .unwrap_err();
    assert_eq!(err.code, "ssrf_blocked", "unexpected error: {err}");
}

#[test]
fn ipv6_loopback_and_private_literals_are_refused_by_url_validation() {
    use chromatin_lite::http::validate_url;
    let config = FetchConfig::default();
    for raw in ["http://[::1]/", "http://[fd00::1]/", "http://[fe80::1]/", "http://[::ffff:127.0.0.1]/", "http://[64:ff9b::7f00:1]/"] {
        let url = url::Url::parse(raw).unwrap();
        let err = match validate_url(&url, &config) {
            Ok(()) => panic!("{raw} was allowed (host={:?})", url.host()),
            Err(err) => err,
        };
        assert_eq!(err.code, "ssrf_blocked", "{raw}: {err}");
    }
}

#[test]
fn cookie_jar_enforces_host_only_domain_and_httponly_overwrite() {
    use chromatin_lite::http::CookieJar;
    let mut jar = CookieJar::new();
    let origin = url::Url::parse("http://example.com/app").unwrap();
    jar.store_from(
        &origin,
        &[
            "host=1; Path=/".to_string(),
            "dom=1; Domain=example.com; Path=/".to_string(),
            "sec=hidden; Path=/; HttpOnly".to_string(),
            "domsec=hidden; Domain=example.com; Path=/; HttpOnly".to_string(),
        ],
    );
    let sub = url::Url::parse("http://sub.example.com/").unwrap();
    let sub_header = jar.header_for(&sub).unwrap_or_default();
    assert!(sub_header.contains("dom=1"), "Domain cookie should reach subdomain: {sub_header}");
    assert!(sub_header.contains("domsec=hidden"), "Domain HttpOnly cookie should reach subdomain: {sub_header}");
    assert!(!sub_header.split("; ").any(|cookie| cookie.starts_with("host=")), "host-only cookie must not reach subdomain: {sub_header}");
    assert!(!sub_header.split("; ").any(|cookie| cookie.starts_with("sec=")), "host-only HttpOnly cookie must not reach subdomain: {sub_header}");

    let origin_header = jar.header_for(&origin).unwrap_or_default();
    assert!(origin_header.contains("host=1") && origin_header.contains("sec=hidden"), "{origin_header}");
    let doc = jar.document_cookie(&origin);
    assert!(doc.contains("host=1") && doc.contains("dom=1"), "visible cookies missing: {doc}");
    assert!(!doc.contains("sec=") && !doc.contains("domsec="), "HttpOnly cookie exposed to document.cookie: {doc}");

    jar.set_document_cookie(&origin, "sec=evil; Path=/");
    let after = jar.header_for(&origin).unwrap_or_default();
    assert!(after.contains("sec=hidden"), "HttpOnly cookie lost after script overwrite attempt: {after}");
    assert!(!after.contains("sec=evil"), "script overwrote HttpOnly cookie: {after}");
    assert!(!jar.document_cookie(&origin).contains("sec="));

    jar.set_document_cookie(&origin, "fresh=yes; Path=/; HttpOnly");
    let fresh_header = jar.header_for(&origin).unwrap_or_default();
    assert!(fresh_header.contains("fresh=yes"), "{fresh_header}");
    assert!(jar.document_cookie(&origin).contains("fresh=yes"), "script-set cookie must remain script-visible even if HttpOnly attribute was supplied");
}
