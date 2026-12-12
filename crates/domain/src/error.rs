use thiserror::Error;

#[derive(Debug, Error, Clone)]
pub enum DomainError {
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("model not found: {0}")]
    ModelNotFound(String),

    #[error("unsupported media: {0}")]
    UnsupportedMedia(String),

    #[error("model {model} does not support vision; use a vision-capable model for image input")]
    ImageOnTextModel { model: String },

    #[error("upstream error ({status}): {message}")]
    Upstream {
        status: u16,
        message: String,
        #[allow(dead_code)]
        upstream_type: Option<String>,
    },

    #[error("upstream unavailable: {0}")]
    UpstreamUnavailable(String),

    #[error("credential unavailable: {0}")]
    CredentialUnavailable(String),

    #[error("local authentication failed")]
    LocalAuthFailed,
}

impl DomainError {
    pub fn invalid(msg: impl Into<String>) -> Self {
        DomainError::InvalidRequest(msg.into())
    }
    pub fn unsupported(msg: impl Into<String>) -> Self {
        DomainError::UnsupportedMedia(msg.into())
    }
    pub fn upstream(status: u16, message: impl Into<String>) -> Self {
        DomainError::Upstream {
            status,
            message: message.into(),
            upstream_type: None,
        }
    }
    pub fn is_model_not_found(&self) -> bool {
        matches!(self, DomainError::ModelNotFound(_))
    }
}
