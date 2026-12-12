pub mod anthropic;
pub mod chat;
pub mod error_render;
pub mod media;
pub mod responses;

use muse_router_domain::DomainError;
use serde_json::Value;

pub fn as_str(v: &Value) -> Option<&str> {
    v.as_str()
}

pub fn req_str<'a>(v: &'a Value, field: &str) -> Result<&'a str, DomainError> {
    v.get(field)
        .and_then(|x| x.as_str())
        .ok_or_else(|| DomainError::invalid(format!("missing or invalid '{field}'")))
}

pub fn opt_str(v: &Value, field: &str) -> Option<String> {
    v.get(field).and_then(|x| x.as_str()).map(|s| s.to_string())
}

pub fn invalid<T>(msg: impl Into<String>) -> Result<T, DomainError> {
    Err(DomainError::invalid(msg.into()))
}
