use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use muse_router_domain::DomainError;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, Default)]
pub struct FileConfig {
    pub bind: Option<String>,
    pub credential_file: Option<String>,
    pub default_model: Option<String>,
    pub small_fast_model: Option<String>,
    pub max_request_body_bytes: Option<usize>,
    pub max_media_bytes_per_image: Option<usize>,
    pub max_media_bytes_total: Option<usize>,
    pub upstream_timeout_secs: Option<u64>,
    pub upstream_base_url: Option<String>,
    #[serde(default)]
    pub model_aliases: BTreeMap<String, String>,
}

pub fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(path)
}

pub fn default_config_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".muse-router").join("config.toml");
    }
    PathBuf::from("~/.muse-router/config.toml")
}

/// Load config if the file exists; missing file yields defaults.
pub fn load(path: &Path) -> Result<FileConfig, DomainError> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text)
            .map_err(|e| DomainError::invalid(format!("invalid config {}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FileConfig::default()),
        Err(e) => Err(DomainError::invalid(format!(
            "cannot read config {}: {e}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_example() {
        let cfg: FileConfig = toml::from_str(
            "bind = \"127.0.0.1:8787\"\ndefault_model = \"muse-spark-1.3-contributor\"\n[model_aliases]\n\"claude-haiku-*\" = \"muse-ember-1.1\"\n",
        )
        .unwrap();
        assert_eq!(cfg.bind.as_deref(), Some("127.0.0.1:8787"));
        assert_eq!(
            cfg.model_aliases.get("claude-haiku-*").map(|s| s.as_str()),
            Some("muse-ember-1.1")
        );
    }
}
