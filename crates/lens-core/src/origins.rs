use url::Url;

use crate::error::{EXIT_FAILURE, EXIT_USAGE, LensError};

fn parse_url(input: &str) -> Result<Url, LensError> {
    Url::parse(input).map_err(|_| LensError::new("invalid_url", format!("Invalid URL: {input}"), EXIT_USAGE))
}

pub fn canonical_origin(input: &str) -> Result<String, LensError> {
    let url = parse_url(input)?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err(LensError::new(
            "invalid_url",
            format!("Unsupported URL protocol: {}", url.scheme()),
            EXIT_USAGE,
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(LensError::new(
            "invalid_url",
            "URLs with embedded credentials are not allowed here.",
            EXIT_USAGE,
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| LensError::new("invalid_url", "URL host is required.", EXIT_USAGE))?
        .to_lowercase();
    let default_port = if url.scheme() == "https" { 443 } else { 80 };
    let port = match url.port() {
        Some(value) if value != default_port => format!(":{value}"),
        _ => String::new(),
    };
    Ok(format!("{}://{host}{port}", url.scheme()))
}

fn untrusted(reason: &str, message: &str, details: serde_json::Value) -> LensError {
    let mut map = serde_json::Map::new();
    map.insert("reason".to_string(), serde_json::Value::String(reason.to_string()));
    if let serde_json::Value::Object(extra) = details {
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    LensError::new("untrusted_verification_link", message, EXIT_FAILURE)
        .with_details(serde_json::Value::Object(map))
}

fn assert_https_verification_url(
    url: &Url,
    expected_canonical: &str,
    expected_host: &str,
) -> Result<String, LensError> {
    if url.scheme() != "https" {
        return Err(untrusted(
            "not_https",
            "Verification links must use HTTPS.",
            serde_json::json!({ "url": url.as_str() }),
        ));
    }
    let canonical = canonical_origin(url.as_str()).map_err(|err| {
        untrusted(
            "origin_mismatch",
            &err.message,
            serde_json::json!({ "url": url.as_str() }),
        )
    })?;
    let host = url.host_str().unwrap_or("").to_lowercase();
    if host.starts_with("xn--") && host != expected_host {
        return Err(untrusted(
            "punycode_lookalike",
            "Verification link uses a punycode host that does not match the expected origin.",
            serde_json::json!({
                "url": url.as_str(),
                "host": host,
                "expectedOrigin": expected_canonical,
            }),
        ));
    }
    if canonical != expected_canonical {
        return Err(untrusted(
            "origin_mismatch",
            "Verification link origin does not match the expected signup origin.",
            serde_json::json!({
                "url": url.as_str(),
                "origin": canonical,
                "expectedOrigin": expected_canonical,
            }),
        ));
    }
    Ok(canonical)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedLink {
    pub url: String,
    pub origin: String,
    pub hops: Vec<String>,
}

pub fn validate_verification_link<F>(
    link_url: &str,
    expected_origin: &str,
    follow_redirect: F,
    max_hops: usize,
) -> Result<VerifiedLink, LensError>
where
    F: Fn(&str) -> Option<String>,
{
    let expected_canonical = canonical_origin(expected_origin)?;
    let expected_url = parse_url(expected_origin)?;
    if expected_url.scheme() != "https" {
        return Err(LensError::new(
            "invalid_url",
            "Expected signup origin must be HTTPS for verification links.",
            EXIT_USAGE,
        ));
    }
    let expected_host = expected_url.host_str().unwrap_or("").to_lowercase();
    let mut current = parse_url(link_url)?.to_string();
    let mut hops = Vec::new();
    for _ in 0..=max_hops {
        let parsed = parse_url(&current)?;
        assert_https_verification_url(&parsed, &expected_canonical, &expected_host)?;
        hops.push(current.clone());
        match follow_redirect(&current) {
            None => {
                return Ok(VerifiedLink {
                    url: current,
                    origin: expected_canonical,
                    hops,
                });
            }
            Some(next) => {
                let resolved = parsed
                    .join(&next)
                    .map_err(|_| untrusted("origin_mismatch", "Invalid redirect target.", serde_json::json!({ "url": next })))?;
                current = resolved.to_string();
            }
        }
    }
    Err(untrusted(
        "too_many_redirects",
        "Verification link exceeded the redirect hop limit.",
        serde_json::json!({
            "url": current,
            "expectedOrigin": expected_canonical,
            "hops": hops,
        }),
    ))
}

pub fn assert_code_submission_origin(page_url: &str, expected_origin: &str) -> Result<String, LensError> {
    let expected = canonical_origin(expected_origin)?;
    let actual = canonical_origin(page_url)?;
    if actual != expected {
        return Err(LensError::new(
            "untrusted_code_submission",
            "Verification codes may only be submitted to the expected signup origin.",
            EXIT_FAILURE,
        )
        .with_details(serde_json::json!({
            "pageOrigin": actual,
            "expectedOrigin": expected,
        })));
    }
    Ok(actual)
}
