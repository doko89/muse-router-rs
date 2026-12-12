use muse_router_domain::DomainError;

use crate::model_catalog::{ResolvedModel, lookup};
use crate::settings::RouterSettings;

const PROVIDER_PREFIXES: &[&str] = &["muse-code/", "meta/", "openai/"];

/// Normalize for matching: trim, strip a known provider prefix, lowercase.
pub fn normalize(name: &str) -> String {
    let mut s = name.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        if let Some(p) = PROVIDER_PREFIXES.iter().find(|p| lower.starts_with(**p)) {
            s = &s[p.len()..];
        } else {
            break;
        }
    }
    s.trim().to_ascii_lowercase()
}

fn glob_match(pattern: &str, value: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        value.starts_with(prefix)
    } else {
        pattern == value
    }
}

fn from_upstream(upstream: &str, echo: &str) -> ResolvedModel {
    match lookup(upstream) {
        Some(info) => ResolvedModel {
            upstream: upstream.to_string(),
            echo: echo.to_string(),
            vision: info.vision,
            max_output_tokens: info.max_output_tokens,
            max_effort: info.max_effort,
        },
        None => ResolvedModel {
            // Unknown muse-* : conservative capabilities.
            upstream: upstream.to_string(),
            echo: echo.to_string(),
            vision: false,
            max_output_tokens: None,
            max_effort: muse_router_domain::Effort::XHigh,
        },
    }
}

/// Resolution order (spec "Kontrak routing model"):
/// assetgen-* always rejected; exact catalog; special small/fast names;
/// alias globs; unknown muse-* passed through; anything else rejected.
/// Empty name resolves to the configured default model.
pub fn resolve(client_name: &str, settings: &RouterSettings) -> Result<ResolvedModel, DomainError> {
    let echo = if client_name.trim().is_empty() {
        settings.default_model.clone()
    } else {
        client_name.trim().to_string()
    };
    let norm = normalize(&echo);

    if norm.is_empty() {
        return Ok(from_upstream(
            &normalize(&settings.default_model),
            &settings.default_model,
        ));
    }
    if norm.starts_with("assetgen-") || norm.starts_with("assetgen_") {
        return Err(DomainError::ModelNotFound(format!(
            "model '{echo}' is not a chat model and is not available on chat endpoints"
        )));
    }
    if matches!(
        norm.as_str(),
        "small" | "fast" | "small-fast" | "small_fast"
    ) {
        let up = normalize(&settings.small_fast_model);
        return Ok(from_upstream(&up, &echo));
    }
    if lookup(&norm).is_some() {
        return Ok(from_upstream(&norm, &echo));
    }
    // GPT-5.x tier names (Sol/Terra/Luna) map by tier before the generic
    // `gpt-5*` alias below can swallow them into the default model:
    // sol (flagship) -> wonder, terra (mid) -> spark contributor,
    // luna (small/fast) -> ember. Token match on alphanumeric segments,
    // so e.g. "solar" does not count as "sol".
    if norm.starts_with("gpt") || matches!(norm.as_str(), "sol" | "terra" | "luna") {
        let tokens: Vec<&str> = norm
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .collect();
        let tier_target = if tokens.contains(&"sol") {
            Some("muse-wonder-1.0")
        } else if tokens.contains(&"terra") {
            Some("muse-spark-1.3-contributor")
        } else if tokens.contains(&"luna") {
            Some("muse-ember-1.1")
        } else {
            None
        };
        if let Some(up) = tier_target {
            return Ok(from_upstream(up, &echo));
        }
    }
    for (pattern, target) in &settings.aliases {
        if glob_match(&pattern.to_ascii_lowercase(), &norm) {
            let up = normalize(target);
            if up.starts_with("assetgen-") {
                return Err(DomainError::ModelNotFound(format!(
                    "model '{echo}' is not a chat model"
                )));
            }
            // Alias target may itself be the literal token for the default model.
            return Ok(from_upstream(&up, &echo));
        }
    }
    if norm.starts_with("muse-") {
        return Ok(from_upstream(&norm, &echo));
    }
    // Safety net: unknown claude-* names map to the default model so Claude
    // Code's built-in defaults never hard-fail against an empty alias table.
    if norm.starts_with("claude-") {
        let up = normalize(&settings.default_model);
        return Ok(from_upstream(&up, &echo));
    }
    Err(DomainError::ModelNotFound(format!(
        "model '{echo}' is not known; configure a known muse-* model or a router alias"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> RouterSettings {
        RouterSettings::default()
    }

    #[test]
    fn exact_catalog_and_provider_prefix() {
        let r = resolve("muse-spark-1.3-contributor", &settings()).unwrap();
        assert_eq!(r.upstream, "muse-spark-1.3-contributor");
        assert!(r.vision);
        let r = resolve("muse-code/muse-wonder-1.0", &settings()).unwrap();
        assert_eq!(r.upstream, "muse-wonder-1.0");
        assert_eq!(r.max_effort, muse_router_domain::Effort::Max);
    }

    #[test]
    fn aliases_and_unknowns() {
        assert_eq!(
            resolve("claude-sonnet-4-5", &settings()).unwrap().upstream,
            "muse-spark-1.3-contributor"
        );
        assert_eq!(
            resolve("claude-haiku-3-5", &settings()).unwrap().upstream,
            "muse-ember-1.1"
        );
        assert_eq!(
            resolve("gpt-5", &settings()).unwrap().upstream,
            "muse-spark-1.3-contributor"
        );
        assert_eq!(
            resolve("muse-spark-9.9", &settings()).unwrap().upstream,
            "muse-spark-9.9"
        );
        assert!(!resolve("muse-spark-9.9", &settings()).unwrap().vision);
        // GPT-5.x tiers: sol -> wonder, terra -> spark contributor, luna -> ember
        assert_eq!(
            resolve("gpt-5.6-sol", &settings()).unwrap().upstream,
            "muse-wonder-1.0"
        );
        assert_eq!(
            resolve("openai/gpt-5.6-terra", &settings())
                .unwrap()
                .upstream,
            "muse-spark-1.3-contributor"
        );
        let luna = resolve("gpt-5.6-luna", &settings()).unwrap();
        assert_eq!(luna.upstream, "muse-ember-1.1");
        assert!(!luna.vision);
        assert_eq!(
            resolve("sol", &settings()).unwrap().upstream,
            "muse-wonder-1.0"
        );
        assert!(resolve("gpt-solarium", &settings()).is_err());
        assert!(resolve("gpt-4o", &settings()).is_err());
        assert!(resolve("assetgen-nano-1.0", &settings()).is_err());
        assert_eq!(
            resolve("", &settings()).unwrap().upstream,
            "muse-spark-1.3-contributor"
        );
    }
}
