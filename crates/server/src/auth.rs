use axum::http::HeaderMap;
use secrecy::{ExposeSecret, SecretString};
use subtle::ConstantTimeEq;

/// Constant-time local-token check. Accepts `Authorization: Bearer <t>`
/// or `x-api-key: <t>` (router accepts both on every /v1 endpoint).
pub fn token_ok(headers: &HeaderMap, expected: &SecretString) -> bool {
    let expected = expected.expose_secret();
    if expected.is_empty() {
        return true; // no local token configured (loopback-only mode)
    }
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(v) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        candidates.push(v.trim());
    }
    if let Some(v) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let v = v.trim();
        if let Some(rest) = v.strip_prefix("Bearer ") {
            candidates.push(rest.trim());
        } else if let Some(rest) = v.strip_prefix("bearer ") {
            candidates.push(rest.trim());
        } else {
            candidates.push(v);
        }
    }
    candidates
        .iter()
        .any(|c| c.len() == expected.len() && c.as_bytes().ct_eq(expected.as_bytes()).into())
}

pub fn is_loopback(bind: &str) -> bool {
    let host: &str = if let Some(rest) = bind.strip_prefix('[') {
        // IPv6 literal: [::1]:8787
        match rest.find(']') {
            Some(end) => &rest[..end],
            None => rest,
        }
    } else {
        match bind.rsplit_once(':') {
            Some((h, _port)) => h,
            None => bind,
        }
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1") || host.starts_with("127.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn token_checks() {
        let expected = SecretString::from("s3cret".to_string());
        let mut h = HeaderMap::new();
        assert!(!token_ok(&h, &expected));
        h.insert("x-api-key", HeaderValue::from_static("s3cret"));
        assert!(token_ok(&h, &expected));
        let mut h = HeaderMap::new();
        h.insert(
            axum::http::header::AUTHORIZATION,
            HeaderValue::from_static("Bearer s3cret"),
        );
        assert!(token_ok(&h, &expected));
        let mut h = HeaderMap::new();
        h.insert(
            axum::http::header::AUTHORIZATION,
            HeaderValue::from_static("Bearer wrong1"),
        );
        assert!(!token_ok(&h, &expected));
        // empty expected = open (loopback mode)
        assert!(token_ok(
            &HeaderMap::new(),
            &SecretString::from("".to_string())
        ));
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback("127.0.0.1:8787"));
        assert!(is_loopback("localhost:8787"));
        assert!(is_loopback("[::1]:8787"));
        assert!(!is_loopback("0.0.0.0:8787"));
    }
}
