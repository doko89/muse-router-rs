use std::time::Duration;

use muse_router_domain::DomainError;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

/// Mint endpoint.
pub const MINT_URL: &str = "https://api.meta.ai/muse-code/key";

/// Parsed POST /muse-code/key response (shape mirrors the reference router).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MintResponse {
    pub api_key: Option<String>,
    pub require_payment_action_url: Option<String>,
    #[serde(default)]
    pub require_payment: bool,
    pub action_url: Option<String>,
    #[serde(default)]
    pub user_email: String,
    #[serde(default)]
    pub user_id: String,
    pub is_subs_active: Option<bool>,
    pub subs_tier_name: Option<String>,
    pub subs_usage: Option<serde_json::Value>,
}

impl MintResponse {
    pub fn action_url_value(&self) -> &str {
        self.require_payment_action_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(self.action_url.as_deref())
            .unwrap_or("")
    }
    pub fn tier_name(&self) -> &str {
        self.subs_tier_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
    }
    /// Stable account identity: user_id, else lowercased user_email.
    pub fn account(&self) -> String {
        let id = self.user_id.trim();
        if !id.is_empty() {
            return id.to_string();
        }
        self.user_email.trim().to_lowercase()
    }
}

/// Strict validation for the interactive login flow (reference semantics):
/// active subscription, api_key present (or a payment action to surface),
/// and a stable account identity.
pub fn validate_key_response(resp: &MintResponse) -> Result<String, DomainError> {
    if resp.is_subs_active == Some(false) {
        return Err(DomainError::CredentialUnavailable(
            "Muse Code subscription is inactive".into(),
        ));
    }
    let api_key = resp.api_key.as_deref().map(str::trim).unwrap_or("");
    if api_key.is_empty() {
        let action = resp.action_url_value().trim();
        if resp.require_payment || !action.is_empty() {
            if !action.is_empty() {
                return Err(DomainError::CredentialUnavailable(format!(
                    "Muse Code subscription is required: {action}"
                )));
            }
            return Err(DomainError::CredentialUnavailable(
                "Muse Code subscription is required".into(),
            ));
        }
        return Err(DomainError::CredentialUnavailable(
            "Muse Code key response is missing api_key".into(),
        ));
    }
    if resp.account().is_empty() {
        return Err(DomainError::CredentialUnavailable(
            "Muse Code key response is missing a stable account identity".into(),
        ));
    }
    Ok(api_key.to_string())
}

fn lenient_api_key(resp: &MintResponse) -> Result<SecretString, DomainError> {
    if resp.is_subs_active == Some(false) {
        return Err(DomainError::CredentialUnavailable(
            "Muse Code subscription is inactive".into(),
        ));
    }
    let has_key = resp.api_key.as_deref().is_some_and(|s| !s.is_empty());
    if resp.require_payment || (!has_key && resp.action_url.is_some()) {
        return Err(DomainError::CredentialUnavailable(format!(
            "Muse Code subscription requires payment/onboarding: {}",
            resp.action_url_value()
        )));
    }
    let key = resp
        .api_key
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DomainError::CredentialUnavailable("mint response contains no api_key".into())
        })?;
    Ok(SecretString::from(key.to_string()))
}

/// POST /muse-code/key with an oauth token; returns the parsed response.
pub async fn mint_key(
    oauth_token: &SecretString,
    mint_url: &str,
) -> Result<MintResponse, DomainError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| {
            DomainError::CredentialUnavailable(format!("mint client build failed: {e}"))
        })?;
    let resp = client
        .post(mint_url)
        .header(
            "Authorization",
            format!("Bearer {}", oauth_token.expose_secret()),
        )
        .header("x-api-version", "1.0.0")
        .json(&serde_json::json!({"onboard": true}))
        .send()
        .await
        .map_err(|e| DomainError::CredentialUnavailable(format!("mint request failed: {e}")))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if status == 429 {
        return Err(DomainError::CredentialUnavailable(
            "mint endpoint rate-limited (429); retry after backoff".into(),
        ));
    }
    if !(200..300).contains(&status) {
        return Err(DomainError::CredentialUnavailable(format!(
            "mint endpoint returned status {status}"
        )));
    }
    serde_json::from_str::<MintResponse>(&text)
        .map_err(|_| DomainError::CredentialUnavailable("mint response is not valid JSON".into()))
}

/// Mint an apiKey from an oauthAccessToken. Called at most once per process
/// by the credential provider (with an in-memory cache + 429 backoff).
pub async fn mint_api_key(
    oauth_token: &SecretString,
    mint_url: &str,
) -> Result<SecretString, DomainError> {
    let resp = mint_key(oauth_token, mint_url).await?;
    lenient_api_key(&resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(json: &str) -> MintResponse {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn strict_validation_rules() {
        assert_eq!(
            validate_key_response(&resp(
                r#"{"api_key":"k1","user_id":"u1","is_subs_active":true}"#
            ))
            .unwrap(),
            "k1"
        );
        // inactive subscription
        assert!(
            validate_key_response(&resp(
                r#"{"api_key":"k1","user_id":"u1","is_subs_active":false}"#
            ))
            .is_err()
        );
        // payment required surfaces action url
        let e = validate_key_response(&resp(
            r#"{"require_payment":true,"require_payment_action_url":"https://example.com/pay","user_id":"u1"}"#
        ))
        .unwrap_err();
        assert!(e.to_string().contains("example.com/pay"), "{e}");
        // missing identity rejected even with a key
        assert!(validate_key_response(&resp(r#"{"api_key":"k1"}"#)).is_err());
        // email counts as identity (lowercased)
        assert!(
            validate_key_response(&resp(r#"{"api_key":"k1","user_email":"User@Example.com"}"#))
                .is_ok()
        );
        // missing key and no payment signal
        assert!(validate_key_response(&resp(r#"{"user_id":"u1"}"#)).is_err());
    }
}
