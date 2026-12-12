use muse_router_server::{auth, routes};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;
use muse_router_adapters::config::{self, FileConfig};
use muse_router_adapters::credential::{FileCredentialProvider, default_credential_path};
use muse_router_adapters::meta::{DEFAULT_BASE_URL, MetaClient};
use muse_router_application::{RouteCompletion, RouterSettings};
use muse_router_domain::CredentialProvider;
use secrecy::SecretString;

#[derive(Debug, Parser)]
#[command(
    name = "muse-router",
    about = "Local multi-dialect router to the Muse upstream (Responses API)"
)]
struct Args {
    /// Bind address (env: MUSE_ROUTER_BIND)
    #[arg(long, env = "MUSE_ROUTER_BIND")]
    bind: Option<String>,
    /// Config file path
    #[arg(long)]
    config: Option<PathBuf>,
    /// Credential file path
    #[arg(long)]
    credential_file: Option<PathBuf>,
    /// Upstream base URL (for testing against a mock)
    #[arg(long, env = "MUSE_ROUTER_UPSTREAM_BASE_URL")]
    upstream_base_url: Option<String>,
    /// Local token (env: MUSE_ROUTER_TOKEN). Prefer env over this flag.
    #[arg(long, env = "MUSE_ROUTER_TOKEN")]
    local_token: Option<String>,
    /// Direct apiKey (env: MUSE_ROUTER_API_KEY), e.g. pay-as-you-go testing
    #[arg(long, env = "MUSE_ROUTER_API_KEY")]
    api_key: Option<String>,
}

/// Env keys a `.env` file may set. Process env always wins over `.env`.
const DOTENV_KEYS: &[&str] = &[
    "MUSE_ROUTER_BIND",
    "MUSE_ROUTER_TOKEN",
    "MUSE_ROUTER_API_KEY",
    "MUSE_ROUTER_UPSTREAM_BASE_URL",
    "PORT",
];

fn parse_dotenv_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export ").unwrap_or(line);
    let (key, value) = line.split_once('=')?;
    let key = key.trim();
    if !DOTENV_KEYS.contains(&key) {
        return None;
    }
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
        .unwrap_or(value);
    Some((key.to_string(), value.to_string()))
}

/// Load `.env` from the working directory (if present). Returns whitelisted
/// key/value pairs; callers consult process env first, so process env wins.
fn load_dotenv() -> std::collections::HashMap<String, String> {
    let path = PathBuf::from(".env");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return std::collections::HashMap::new();
    };
    tracing::info!(path = ".env", "loaded .env (process env takes precedence)");
    text.lines().filter_map(parse_dotenv_line).collect()
}

/// Config path: explicit flag, else `~/.muse-router/config.toml` when it
/// exists, else `./config.toml` in the working directory when it exists
/// (the deployed-service layout), else the default path (missing = defaults).
fn resolve_config_path(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    let default_path = config::default_config_path();
    if default_path.exists() {
        return default_path;
    }
    let cwd_path = PathBuf::from("config.toml");
    if cwd_path.exists() {
        return cwd_path;
    }
    default_path
}

fn settings_from_file(cfg: &FileConfig) -> RouterSettings {
    let mut s = RouterSettings::default();
    if let Some(m) = &cfg.default_model {
        s.default_model = m.clone();
    }
    if let Some(m) = &cfg.small_fast_model {
        s.small_fast_model = m.clone();
    }
    if let Some(n) = cfg.max_media_bytes_per_image {
        s.max_media_bytes_per_image = n;
    }
    if let Some(n) = cfg.max_media_bytes_total {
        s.max_media_bytes_total = n;
    }
    if !cfg.model_aliases.is_empty() {
        // File aliases replace the built-in defaults when present.
        s.aliases = cfg
            .model_aliases
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
    }
    s
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let dotenv = load_dotenv();
    let from_dotenv = |key: &str| dotenv.get(key).cloned();
    let args = Args::parse();
    let config_path = resolve_config_path(args.config.clone());
    let file_cfg = config::load(&config_path)
        .map_err(|e| anyhow::anyhow!("{e}"))
        .with_context(|| format!("loading config {}", config_path.display()))?;

    // Precedence: flag > process env > .env > config file > default.
    // In .env, PORT alone binds loopback on that port.
    let bind = args
        .bind
        .clone()
        .or_else(|| std::env::var("MUSE_ROUTER_BIND").ok())
        .or_else(|| from_dotenv("MUSE_ROUTER_BIND"))
        .or_else(|| from_dotenv("PORT").map(|p| format!("127.0.0.1:{p}")))
        .or_else(|| file_cfg.bind.clone())
        .unwrap_or_else(|| "127.0.0.1:8787".to_string());
    let local_token = args
        .local_token
        .clone()
        .or_else(|| std::env::var("MUSE_ROUTER_TOKEN").ok())
        .or_else(|| from_dotenv("MUSE_ROUTER_TOKEN"))
        .unwrap_or_default();
    if !auth::is_loopback(&bind) && local_token.is_empty() {
        bail!(
            "bind {bind} is not loopback; set MUSE_ROUTER_TOKEN (refusing to start without a local token)"
        );
    }

    let credential_path = args
        .credential_file
        .clone()
        .or_else(|| {
            file_cfg
                .credential_file
                .as_deref()
                .map(config::expand_tilde)
        })
        .unwrap_or_else(default_credential_path);
    FileCredentialProvider::warn_loose_permissions(&credential_path);
    let env_api_key = args
        .api_key
        .clone()
        .or_else(|| std::env::var("MUSE_ROUTER_API_KEY").ok())
        .or_else(|| from_dotenv("MUSE_ROUTER_API_KEY"));
    let credential: Arc<dyn CredentialProvider> = Arc::new(FileCredentialProvider::from_file(
        &credential_path,
        env_api_key,
    ));
    let credential_ready = {
        let c = credential.clone();
        Arc::new(move || c.is_ready()) as Arc<dyn Fn() -> bool + Send + Sync>
    };

    let upstream_url = args
        .upstream_base_url
        .clone()
        .or_else(|| std::env::var("MUSE_ROUTER_UPSTREAM_BASE_URL").ok())
        .or_else(|| from_dotenv("MUSE_ROUTER_UPSTREAM_BASE_URL"))
        .or_else(|| file_cfg.upstream_base_url.clone())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
    let idle = Duration::from_secs(file_cfg.upstream_timeout_secs.unwrap_or(600));
    let provider = Arc::new(
        MetaClient::new(upstream_url.clone(), credential.clone(), idle)
            .map_err(|e| anyhow::anyhow!("{e}"))?,
    );
    let settings = settings_from_file(&file_cfg);
    let completion = Arc::new(RouteCompletion::new(provider, settings));
    let max_body = file_cfg.max_request_body_bytes.unwrap_or(16 * 1024 * 1024);

    let state = routes::AppState {
        completion,
        local_token: SecretString::from(local_token),
        credential_ready,
        max_media_per_image: file_cfg
            .max_media_bytes_per_image
            .unwrap_or(10 * 1024 * 1024),
        max_media_total: file_cfg.max_media_bytes_total.unwrap_or(12 * 1024 * 1024),
    };
    let app = routes::build_router(state, max_body);

    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    tracing::info!(bind = %bind, upstream = %upstream_url, "muse-router listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("shutdown signal received");
        })
        .await
        .context("server error")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dotenv_parsing() {
        assert_eq!(
            parse_dotenv_line("PORT=8787"),
            Some(("PORT".into(), "8787".into()))
        );
        assert_eq!(
            parse_dotenv_line("MUSE_ROUTER_TOKEN=\"secret\""),
            Some(("MUSE_ROUTER_TOKEN".into(), "secret".into()))
        );
        assert_eq!(
            parse_dotenv_line("export MUSE_ROUTER_BIND=127.0.0.1:9999"),
            Some(("MUSE_ROUTER_BIND".into(), "127.0.0.1:9999".into()))
        );
        assert_eq!(parse_dotenv_line("# comment"), None);
        assert_eq!(parse_dotenv_line(""), None);
        assert_eq!(parse_dotenv_line("OTHER_SECRET=x"), None);
        assert_eq!(parse_dotenv_line("noequals"), None);
    }
}
