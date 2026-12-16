use muse_router_domain::Effort;

/// Router-side model catalog (upstream `/v1/models` carries no capabilities).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: &'static str,
    pub vision: bool,
    pub max_output_tokens: Option<u32>,
    pub max_effort: Effort,
}

pub const CATALOG: &[ModelInfo] = &[
    ModelInfo {
        id: "muse-spark-1.1",
        vision: true,
        max_output_tokens: Some(131072),
        max_effort: Effort::XHigh,
    },
    ModelInfo {
        id: "muse-spark-1.2",
        vision: true,
        max_output_tokens: Some(131072),
        max_effort: Effort::XHigh,
    },
    ModelInfo {
        id: "muse-spark-1.2-contributor",
        vision: true,
        max_output_tokens: Some(131072),
        max_effort: Effort::XHigh,
    },
    ModelInfo {
        id: "muse-spark-1.3",
        vision: true,
        max_output_tokens: Some(131072),
        max_effort: Effort::Max,
    },
    ModelInfo {
        id: "muse-spark-1.3-contributor",
        vision: true,
        max_output_tokens: Some(131072),
        max_effort: Effort::Max,
    },
    ModelInfo {
        id: "muse-wonder-1.0",
        vision: true,
        max_output_tokens: Some(131072),
        max_effort: Effort::Max,
    },
    ModelInfo {
        id: "muse-wonder-1.0-contributor",
        vision: true,
        max_output_tokens: Some(131072),
        max_effort: Effort::Max,
    },
    ModelInfo {
        id: "muse-ember-1.0",
        vision: true,
        max_output_tokens: None,
        max_effort: Effort::XHigh,
    },
    ModelInfo {
        id: "muse-ember-1.1",
        vision: true,
        max_output_tokens: None,
        max_effort: Effort::XHigh,
    },
];

pub fn lookup(upstream_name: &str) -> Option<ModelInfo> {
    CATALOG.iter().find(|m| m.id == upstream_name).copied()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModel {
    pub upstream: String,
    pub echo: String,
    pub vision: bool,
    pub max_output_tokens: Option<u32>,
    pub max_effort: Effort,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_expected_capabilities() {
        assert!(lookup("muse-spark-1.3-contributor").unwrap().vision);
        assert_eq!(lookup("muse-spark-1.3").unwrap().max_effort, Effort::Max);
        assert_eq!(lookup("muse-spark-1.1").unwrap().max_effort, Effort::XHigh);
        assert!(lookup("muse-ember-1.1").unwrap().vision);
        assert!(lookup("muse-ember-1.0").unwrap().vision);
        assert!(lookup("assetgen-nano-1.0").is_none());
    }
}
