#[derive(Debug, Clone)]
pub struct RouterSettings {
    pub default_model: String,
    pub small_fast_model: String,
    /// (glob pattern, target upstream model); pattern may end with `*`.
    pub aliases: Vec<(String, String)>,
    pub max_media_bytes_per_image: usize,
    pub max_media_bytes_total: usize,
}

impl Default for RouterSettings {
    fn default() -> Self {
        Self {
            default_model: "muse-spark-1.3-contributor".to_string(),
            small_fast_model: "muse-ember-1.1".to_string(),
            aliases: vec![
                ("claude-haiku-*".into(), "muse-ember-1.1".into()),
                (
                    "claude-sonnet-*".into(),
                    "muse-spark-1.3-contributor".into(),
                ),
                ("claude-opus-*".into(), "muse-wonder-1.0".into()),
                ("gpt-5*".into(), "muse-spark-1.3-contributor".into()),
                ("o4-*".into(), "muse-spark-1.3-contributor".into()),
            ],
            max_media_bytes_per_image: 10 * 1024 * 1024,
            max_media_bytes_total: 12 * 1024 * 1024,
        }
    }
}
