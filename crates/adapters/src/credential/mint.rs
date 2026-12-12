use std::time::Duration;

use muse_router_domain::DomainError;
use secrecy::SecretString;

/// Mint endpoint.
pub const MINT_URL: &str = "https://api.meta.ai/muse-code/key";

/// Mint an apiKey from an oauthAccessToken. Called at most once per process
/// by the credential provider (with an in-memory cache + 429 backoff).
pub async fn mint_api_key(
    oauth_token: &SecretString,
    mint_url: &str,
) -> Result<SecretString, DomainError> {
    use secrecy::ExposeSecret;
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
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| {
        DomainError::CredentialUnavailable("mint response is not valid JSON".into())
    })?;
    if v.get("is_subs_active").and_then(|x| x.as_bool()) == Some(false) {
        return Err(DomainError::CredentialUnavailable(
            "Muse Code subscription is inactive".into(),
        ));
    }
    if v.get("require_payment").and_then(|x| x.as_bool()) == Some(true)
        || (v.get("api_key").is_none() && v.get("action_url").is_some())
    {
        let url = v
            .get("require_payment_action_url")
            .and_then(|x| x.as_str())
            .or_else(|| v.get("action_url").and_then(|x| x.as_str()))
            .unwrap_or("");
        return Err(DomainError::CredentialUnavailable(format!(
            "Muse Code subscription requires payment/onboarding: {url}"
        )));
    }
    let key = v
        .get("api_key")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DomainError::CredentialUnavailable("mint response contains no api_key".into())
        })?;
    Ok(SecretString::from(key.to_string()))
}
