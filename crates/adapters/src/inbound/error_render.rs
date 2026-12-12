use axum::http::StatusCode;
use muse_router_domain::DomainError;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Anthropic,
    OpenAI,
}

pub fn dialect_name(d: Dialect) -> &'static str {
    match d {
        Dialect::Anthropic => "anthropic",
        Dialect::OpenAI => "openai",
    }
}

fn anthropic_type(e: &DomainError, status: u16) -> &'static str {
    match e {
        DomainError::ModelNotFound(_) => "not_found_error",
        DomainError::LocalAuthFailed => "authentication_error",
        DomainError::Upstream { status: s, .. } if *s == 429 => "rate_limit_error",
        DomainError::Upstream { status: s, .. } if *s >= 500 => "overloaded_error",
        _ => {
            let _ = status;
            "invalid_request_error"
        }
    }
}

pub fn render(e: &DomainError, dialect: Dialect) -> (StatusCode, Value) {
    let (status, message, openai_type, code): (StatusCode, String, &str, Option<&str>) = match e {
        DomainError::InvalidRequest(m) | DomainError::UnsupportedMedia(m) => (
            StatusCode::BAD_REQUEST,
            m.clone(),
            "invalid_request_error",
            None,
        ),
        DomainError::ImageOnTextModel { model } => (
            StatusCode::BAD_REQUEST,
            format!(
                "model {model} does not support vision; use a vision-capable model for image input"
            ),
            "invalid_request_error",
            None,
        ),
        DomainError::ModelNotFound(m) => (
            StatusCode::NOT_FOUND,
            m.clone(),
            "model_not_found",
            Some("model_not_found"),
        ),
        DomainError::LocalAuthFailed => (
            StatusCode::UNAUTHORIZED,
            "invalid local token".into(),
            "invalid_api_key",
            Some("invalid_api_key"),
        ),
        DomainError::Upstream {
            status: s, message, ..
        } => {
            let st = StatusCode::from_u16(*s).unwrap_or(StatusCode::BAD_GATEWAY);
            // For Anthropic 403 attestation, do not pass raw upstream body text
            // beyond our sanitized message (meta client already sanitizes).
            (
                st,
                message.clone(),
                if *s == 403 {
                    "permission_error"
                } else if *s == 429 {
                    "rate_limit_error"
                } else if *s >= 500 {
                    "server_error"
                } else {
                    "invalid_request_error"
                },
                None,
            )
        }
        DomainError::UpstreamUnavailable(m) => (
            StatusCode::SERVICE_UNAVAILABLE,
            m.clone(),
            "server_error",
            None,
        ),
        DomainError::CredentialUnavailable(m) => (
            StatusCode::SERVICE_UNAVAILABLE,
            m.clone(),
            "server_error",
            None,
        ),
    };

    let body = match dialect {
        Dialect::Anthropic => json!({
            "type": "error",
            "error": { "type": anthropic_type(e, status.as_u16()), "message": message }
        }),
        Dialect::OpenAI => json!({
            "error": {
                "message": message,
                "type": openai_type,
                "param": null,
                "code": code
            }
        }),
    };
    (status, body)
}

pub fn render_message(msg: &str, dialect: Dialect) -> Value {
    render(&DomainError::invalid(msg.to_string()), dialect).1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_per_dialect() {
        let e = DomainError::ModelNotFound("no such model".into());
        let (s, b) = render(&e, Dialect::Anthropic);
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(b["error"]["type"], "not_found_error");
        let (s, b) = render(&e, Dialect::OpenAI);
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(b["error"]["type"], "model_not_found");
        assert_eq!(b["error"]["code"], "model_not_found");
        let e = DomainError::LocalAuthFailed;
        assert_eq!(
            render(&e, Dialect::Anthropic).1["error"]["type"],
            "authentication_error"
        );
        assert_eq!(
            render(&e, Dialect::OpenAI).1["error"]["type"],
            "invalid_api_key"
        );
        assert_eq!(render(&e, Dialect::OpenAI).0, StatusCode::UNAUTHORIZED);
    }
}
