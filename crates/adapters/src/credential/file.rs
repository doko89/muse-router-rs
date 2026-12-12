use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use muse_router_domain::{CredentialProvider, DomainError, ports::BoxFuture};
use secrecy::SecretString;

use super::mint;

pub fn default_credential_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".muse-router")
            .join("credential.json");
    }
    PathBuf::from("~/.muse-router/credential.json")
}

/// Parse `{oauthAccessToken, apiKey}` (also tolerates snake_case variants).
pub fn parse_credential_json(
    text: &str,
) -> Result<(Option<SecretString>, Option<SecretString>), DomainError> {
    let v: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| DomainError::CredentialUnavailable("credential is not valid JSON".into()))?;
    let get = |keys: &[&str]| -> Option<SecretString> {
        keys.iter()
            .find_map(|k| v.get(*k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()))
            .map(|s| SecretString::from(s.to_string()))
    };
    Ok((
        get(&["oauthAccessToken", "oauth_access_token", "access_token"]),
        get(&["apiKey", "api_key"]),
    ))
}

struct Inner {
    api_key: Option<SecretString>,
    oauth: Option<SecretString>,
    mint_backoff_until: Option<Instant>,
}

/// Credential provider: reads the router's own credential file
/// (`~/.muse-router/credential.json`, `{oauthAccessToken, apiKey}`),
/// optional env apiKey override, and mints once from oauthAccessToken
/// when apiKey is empty. No other tool is invoked at runtime.
pub struct FileCredentialProvider {
    inner: Mutex<Inner>,
    mint_url: String,
}

impl FileCredentialProvider {
    pub fn from_file(path: &Path, env_api_key: Option<String>) -> Self {
        let mut api_key: Option<SecretString> = None;
        let mut oauth: Option<SecretString> = None;
        match std::fs::read_to_string(path) {
            Ok(text) => match parse_credential_json(text.trim()) {
                Ok((o, k)) => {
                    oauth = o;
                    api_key = k;
                }
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "credential file unreadable; continuing without it");
                }
            },
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "credential file not readable");
            }
        }
        if let Some(env_key) = env_api_key.filter(|s| !s.is_empty()) {
            api_key = Some(SecretString::from(env_key));
        }
        Self {
            inner: Mutex::new(Inner {
                api_key,
                oauth,
                mint_backoff_until: None,
            }),
            mint_url: mint::MINT_URL.to_string(),
        }
    }

    pub fn with_mint_url(mut self, url: impl Into<String>) -> Self {
        self.mint_url = url.into();
        self
    }

    /// Warn (do not fail) when the credential file has loose permissions.
    pub fn warn_loose_permissions(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(path)
                && meta.permissions().mode() & 0o077 != 0
            {
                tracing::warn!(
                    path = %path.display(),
                    "credential file has loose permissions; use chmod 600"
                );
            }
        }
        #[cfg(not(unix))]
        let _ = path;
    }
}

impl CredentialProvider for FileCredentialProvider {
    fn api_key<'a>(&'a self) -> BoxFuture<'a, Result<SecretString, DomainError>> {
        Box::pin(async move {
            let oauth_clone = {
                let inner = self.inner.lock().map_err(|_| {
                    DomainError::CredentialUnavailable("credential lock poisoned".into())
                })?;
                if let Some(k) = &inner.api_key {
                    return Ok(k.clone());
                }
                if let Some(until) = inner.mint_backoff_until
                    && Instant::now() < until
                {
                    return Err(DomainError::upstream(
                        503,
                        "credential mint is in rate-limit backoff; retry later",
                    ));
                }
                inner.oauth.clone()
            };
            let oauth = oauth_clone.ok_or_else(|| {
                DomainError::upstream(
                    503,
                    "no credential available: set MUSE_ROUTER_API_KEY or provide ~/.muse-router/credential.json",
                )
            })?;
            match mint::mint_api_key(&oauth, &self.mint_url).await {
                Ok(key) => {
                    let mut inner = self.inner.lock().map_err(|_| {
                        DomainError::CredentialUnavailable("credential lock poisoned".into())
                    })?;
                    inner.api_key = Some(key.clone());
                    inner.mint_backoff_until = None;
                    Ok(key)
                }
                Err(e) => {
                    if e.to_string().contains("429") {
                        if let Ok(mut inner) = self.inner.lock() {
                            inner.mint_backoff_until =
                                Some(Instant::now() + Duration::from_secs(300));
                        }
                        Err(DomainError::upstream(
                            503,
                            "credential mint rate-limited; retry later",
                        ))
                    } else {
                        Err(e)
                    }
                }
            }
        })
    }

    fn is_ready(&self) -> bool {
        match self.inner.lock() {
            Ok(inner) => inner.api_key.is_some() || inner.oauth.is_some(),
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::ExposeSecret;

    #[test]
    fn parse_shapes() {
        let (o, k) = parse_credential_json(r#"{"oauthAccessToken":"o1","apiKey":"k1"}"#).unwrap();
        assert_eq!(o.unwrap().expose_secret(), "o1");
        assert_eq!(k.unwrap().expose_secret(), "k1");
        assert!(parse_credential_json("nope").is_err());
    }

    #[tokio::test]
    async fn env_key_wins() {
        let p = FileCredentialProvider::from_file(
            Path::new("/nonexistent/x.json"),
            Some("envkey".into()),
        );
        assert!(p.is_ready());
        assert_eq!(p.api_key().await.unwrap().expose_secret(), "envkey");
    }
}
