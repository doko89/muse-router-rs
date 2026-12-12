//! RFC 8628 device-code login against Meta's auth endpoints, mirroring the
//! reference Go router (`internal/infrastructure/muse/auth.go`): request a
//! device authorization, poll the token endpoint until the user approves
//! in a browser, then mint the subscription apiKey.

use std::time::Duration;

use muse_router_domain::DomainError;
use secrecy::SecretString;
use serde::Deserialize;

pub const DEFAULT_DEVICE_AUTH_URL: &str = "https://auth.meta.com/oidc/device/authorization/";
pub const DEFAULT_DEVICE_TOKEN_URL: &str = "https://auth.meta.com/oidc/device/token/";
pub const DEFAULT_DEVICE_CLIENT_ID: &str = "1031625952748946";
pub const API_VERSION: &str = "1.0.0";

#[derive(Debug, Clone)]
pub struct DeviceAuth {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub interval: Duration,
    pub expires_in: Duration,
}

impl DeviceAuth {
    /// URL to show the user (complete form preferred, as in the reference).
    pub fn display_url(&self) -> &str {
        if !self.verification_uri_complete.is_empty() {
            &self.verification_uri_complete
        } else {
            &self.verification_uri
        }
    }
}

#[derive(Debug, Deserialize)]
struct DeviceAuthResponse {
    user_code: String,
    device_code: String,
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: String,
    #[serde(default)]
    interval: f64,
    #[serde(default)]
    expires_in: f64,
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn form_body(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn http_client() -> Result<reqwest::Client, DomainError> {
    // Meta's auth edge is picky about client shape (verified empirically):
    // reqwest's default UA gets redirected to facebook.com/unsupportedbrowser,
    // and a full Chrome UA gets a 400. A short Mozilla/5.0 UA over HTTP/1.1
    // (with redirects disabled) receives the JSON device responses.
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .http1_only()
        .user_agent("Mozilla/5.0")
        .build()
        .map_err(|e| DomainError::CredentialUnavailable(format!("http client build failed: {e}")))
}

pub async fn request_device_auth(
    auth_url: &str,
    client_id: &str,
) -> Result<DeviceAuth, DomainError> {
    let client = http_client()?;
    let resp = client
        .post(auth_url)
        .header("Accept", "application/json")
        .header("x-api-version", API_VERSION)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body(&[("client_id", client_id)]))
        .send()
        .await
        .map_err(|e| {
            DomainError::CredentialUnavailable(format!(
                "muse-code device authorization failed: {e}"
            ))
        })?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(DomainError::CredentialUnavailable(format!(
            "device authorization endpoint returned status {status}"
        )));
    }
    let parsed: DeviceAuthResponse = serde_json::from_str(&text).map_err(|_| {
        DomainError::CredentialUnavailable(
            "muse-code device authorization returned invalid JSON".into(),
        )
    })?;
    if parsed.user_code.is_empty()
        || parsed.device_code.is_empty()
        || parsed.verification_uri.is_empty()
    {
        return Err(DomainError::CredentialUnavailable(
            "muse-code device authorization response missing required fields".into(),
        ));
    }
    let interval_secs = if parsed.interval >= 1.0 {
        parsed.interval
    } else {
        5.0
    };
    let expires_secs = if parsed.expires_in > 0.0 {
        parsed.expires_in
    } else {
        600.0
    };
    Ok(DeviceAuth {
        user_code: parsed.user_code,
        device_code: parsed.device_code,
        verification_uri: parsed.verification_uri,
        verification_uri_complete: parsed.verification_uri_complete,
        interval: Duration::from_secs_f64(interval_secs),
        expires_in: Duration::from_secs_f64(expires_secs),
    })
}

#[derive(Debug, PartialEq)]
pub enum PollOutcome {
    Token(String),
    Pending,
    SlowDown,
    Failed(String),
}

/// Classify one token-poll response (pure, unit-tested; mirrors reference).
pub fn classify_poll_response(status: u16, body: &str) -> PollOutcome {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let token = ["access_token", "access"]
        .iter()
        .find_map(|k| v.get(*k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()));
    let error = v.get("error").and_then(|x| x.as_str()).unwrap_or("");
    if let Some(tok) = token
        && error.is_empty()
    {
        return PollOutcome::Token(tok.to_string());
    }
    match error {
        "authorization_pending" | "" => {
            if status >= 500 || (error.is_empty() && (200..300).contains(&status)) {
                PollOutcome::Pending
            } else if error.is_empty() {
                PollOutcome::Failed(format!("muse-code device token request failed: {status}"))
            } else {
                PollOutcome::Pending
            }
        }
        "slow_down" => PollOutcome::SlowDown,
        "expired_token" => {
            PollOutcome::Failed("muse-code device code expired; restart the login".into())
        }
        "access_denied" => PollOutcome::Failed("muse-code device authorization was denied".into()),
        other => {
            let detail = v
                .get("error_description")
                .and_then(|x| x.as_str())
                .unwrap_or(other);
            PollOutcome::Failed(format!(
                "muse-code device token request failed: {status} {}",
                detail.trim()
            ))
        }
    }
}

async fn poll_once(
    client: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    device_code: &str,
) -> PollOutcome {
    let resp = client
        .post(token_url)
        .header("Accept", "application/json")
        .header("x-api-version", API_VERSION)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("client_id", client_id),
            ("device_code", device_code),
        ]))
        .send()
        .await;
    match resp {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            classify_poll_response(status, &text)
        }
        // Transport errors are pending (transient blips must not abort login).
        Err(_) => PollOutcome::Pending,
    }
}

/// Poll the token endpoint until approval, denial, expiry, or Ctrl-C.
/// Transport errors and 5xx responses count as pending.
pub async fn poll_device_token(
    token_url: &str,
    client_id: &str,
    device_code: &str,
    interval: Duration,
    expires_in: Duration,
) -> Result<SecretString, DomainError> {
    let client = http_client()?;
    let deadline = tokio::time::Instant::now() + expires_in;
    let mut wait = if interval.is_zero() {
        Duration::from_secs(5)
    } else {
        interval
    };
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(DomainError::CredentialUnavailable(
                "device flow timed out".into(),
            ));
        }
        match poll_once(&client, token_url, client_id, device_code).await {
            PollOutcome::Token(tok) => return Ok(SecretString::from(tok)),
            PollOutcome::Failed(msg) => {
                return Err(DomainError::CredentialUnavailable(msg));
            }
            PollOutcome::SlowDown => wait += Duration::from_secs(5),
            PollOutcome::Pending => {}
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(DomainError::CredentialUnavailable(
                "device flow timed out".into(),
            ));
        }
        let sleep = wait.min(remaining);
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                return Err(DomainError::CredentialUnavailable("login cancelled".into()));
            }
            _ = tokio::time::sleep(sleep) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_classification() {
        assert_eq!(
            classify_poll_response(200, r#"{"access_token":"tok123"}"#),
            PollOutcome::Token("tok123".into())
        );
        assert_eq!(
            classify_poll_response(200, r#"{"access":"tok9"}"#),
            PollOutcome::Token("tok9".into())
        );
        assert_eq!(
            classify_poll_response(400, r#"{"error":"authorization_pending"}"#),
            PollOutcome::Pending
        );
        assert_eq!(
            classify_poll_response(503, r#"{"error":"authorization_pending"}"#),
            PollOutcome::Pending
        );
        assert_eq!(
            classify_poll_response(429, r#"{"error":"slow_down"}"#),
            PollOutcome::SlowDown
        );
        assert!(matches!(
            classify_poll_response(400, r#"{"error":"expired_token"}"#),
            PollOutcome::Failed(_)
        ));
        assert!(matches!(
            classify_poll_response(400, r#"{"error":"access_denied"}"#),
            PollOutcome::Failed(_)
        ));
        assert!(matches!(
            classify_poll_response(
                400,
                r#"{"error":"invalid_request","error_description":"bad"}"#
            ),
            PollOutcome::Failed(_)
        ));
        assert_eq!(
            classify_poll_response(502, "not json"),
            PollOutcome::Pending
        );
    }
}
