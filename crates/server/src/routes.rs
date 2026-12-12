use std::sync::Arc;

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use muse_router_adapters::inbound::{
    anthropic, chat,
    error_render::{self, Dialect},
    media::MediaBudget,
    responses,
};
use muse_router_application::{CATALOG, RouteCompletion, model_alias};
use muse_router_domain::DomainError;
use secrecy::SecretString;

use crate::auth::token_ok;

#[derive(Clone)]
pub struct AppState {
    pub completion: Arc<RouteCompletion>,
    pub local_token: SecretString,
    pub credential_ready: Arc<dyn Fn() -> bool + Send + Sync>,
    pub max_media_per_image: usize,
    pub max_media_total: usize,
}

fn budget(state: &AppState) -> MediaBudget {
    MediaBudget::from_limits(state.max_media_per_image, state.max_media_total)
}

fn error_response(err: &DomainError, dialect: Dialect) -> Response {
    let (status, body) = error_render::render(err, dialect);
    (status, Json(body)).into_response()
}

async fn guard(state: &AppState, headers: &HeaderMap, dialect: Dialect) -> Result<(), Response> {
    if token_ok(headers, &state.local_token) {
        Ok(())
    } else {
        Err(error_response(&DomainError::LocalAuthFailed, dialect))
    }
}

pub trait SseEncoder: Send + 'static {
    fn encode(&mut self, ev: &muse_router_domain::CanonicalEvent) -> Vec<String>;
    fn encode_error(&mut self, err: &DomainError) -> Vec<String>;
    fn finish(&mut self) -> Vec<String>;
}
impl SseEncoder for responses::ResponsesEncoder {
    fn encode(&mut self, ev: &muse_router_domain::CanonicalEvent) -> Vec<String> {
        responses::ResponsesEncoder::encode(self, ev)
    }
    fn encode_error(&mut self, err: &DomainError) -> Vec<String> {
        responses::ResponsesEncoder::encode_error(self, err)
    }
    fn finish(&mut self) -> Vec<String> {
        responses::ResponsesEncoder::finish(self)
    }
}
impl SseEncoder for chat::ChatEncoder {
    fn encode(&mut self, ev: &muse_router_domain::CanonicalEvent) -> Vec<String> {
        chat::ChatEncoder::encode(self, ev)
    }
    fn encode_error(&mut self, err: &DomainError) -> Vec<String> {
        chat::ChatEncoder::encode_error(self, err)
    }
    fn finish(&mut self) -> Vec<String> {
        chat::ChatEncoder::finish(self)
    }
}
impl SseEncoder for anthropic::AnthropicEncoder {
    fn encode(&mut self, ev: &muse_router_domain::CanonicalEvent) -> Vec<String> {
        anthropic::AnthropicEncoder::encode(self, ev)
    }
    fn encode_error(&mut self, err: &DomainError) -> Vec<String> {
        anthropic::AnthropicEncoder::encode_error(self, err)
    }
    fn finish(&mut self) -> Vec<String> {
        anthropic::AnthropicEncoder::finish(self)
    }
}

fn sse_stream<E: SseEncoder>(
    stream: futures_util::stream::BoxStream<
        'static,
        Result<muse_router_domain::CanonicalEvent, DomainError>,
    >,
    enc: E,
) -> Response {
    use futures_util::StreamExt as _;
    struct St<E> {
        stream: futures_util::stream::BoxStream<
            'static,
            Result<muse_router_domain::CanonicalEvent, DomainError>,
        >,
        enc: E,
        pending: std::collections::VecDeque<String>,
        drained: bool,
    }
    let init = St {
        stream,
        enc,
        pending: Default::default(),
        drained: false,
    };
    let body_stream = futures_util::stream::unfold(init, |mut st| async move {
        if st.pending.is_empty() && !st.drained {
            match st.stream.next().await {
                Some(Ok(ev)) => {
                    for f in st.enc.encode(&ev) {
                        st.pending.push_back(f);
                    }
                }
                Some(Err(e)) => {
                    for f in st.enc.encode_error(&e) {
                        st.pending.push_back(f);
                    }
                    st.drained = true;
                    for f in st.enc.finish() {
                        st.pending.push_back(f);
                    }
                }
                None => {
                    st.drained = true;
                    for f in st.enc.finish() {
                        st.pending.push_back(f);
                    }
                }
            }
        }
        if st.pending.is_empty() {
            if st.drained {
                None
            } else {
                Some((
                    Ok::<axum::body::Bytes, std::io::Error>(axum::body::Bytes::new()),
                    st,
                ))
            }
        } else {
            let joined: String = st.pending.drain(..).collect();
            Some((
                Ok::<axum::body::Bytes, std::io::Error>(axum::body::Bytes::from(joined)),
                st,
            ))
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .body(Body::from_stream(body_stream))
        .expect("valid response builder")
}

use axum::response::IntoResponse as _;

// Typed handlers (Chat needs its own encoder; Responses its own).

async fn responses_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    if let Err(r) = guard(&state, &headers, Dialect::OpenAI).await {
        return r;
    }
    let mut b = budget(&state);
    let req = match responses::parse_request(&body, &mut b) {
        Ok(r) => r,
        Err(e) => return error_response(&e, Dialect::OpenAI),
    };
    let request_id = uuid::Uuid::new_v4().simple().to_string();
    if req.stream {
        match state.completion.execute(req.clone()).await {
            Ok(stream) => sse_stream(
                stream,
                responses::ResponsesEncoder::new(req.client_model.clone(), request_id),
            ),
            Err(e) => error_response(&e, Dialect::OpenAI),
        }
    } else {
        match state.completion.collect(req).await {
            Ok(resp) => Json(responses::render_response(&resp, &request_id)).into_response(),
            Err(e) => error_response(&e, Dialect::OpenAI),
        }
    }
}

async fn chat_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    if let Err(r) = guard(&state, &headers, Dialect::OpenAI).await {
        return r;
    }
    let mut b = budget(&state);
    let req = match chat::parse_request(&body, &mut b) {
        Ok(r) => r,
        Err(e) => return error_response(&e, Dialect::OpenAI),
    };
    let request_id = uuid::Uuid::new_v4().simple().to_string();
    if req.stream {
        match state.completion.execute(req.clone()).await {
            Ok(stream) => sse_stream(
                stream,
                chat::ChatEncoder::new(req.client_model.clone(), request_id),
            ),
            Err(e) => error_response(&e, Dialect::OpenAI),
        }
    } else {
        match state.completion.collect(req).await {
            Ok(resp) => Json(chat::render_completion(&resp, &request_id)).into_response(),
            Err(e) => error_response(&e, Dialect::OpenAI),
        }
    }
}

async fn anthropic_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    if let Err(r) = guard(&state, &headers, Dialect::Anthropic).await {
        return r;
    }
    let mut b = budget(&state);
    let req = match anthropic::parse_request(&body, &mut b) {
        Ok(r) => r,
        Err(e) => return error_response(&e, Dialect::Anthropic),
    };
    let request_id = uuid::Uuid::new_v4().simple().to_string();
    if req.stream {
        match state.completion.execute(req.clone()).await {
            Ok(stream) => sse_stream(
                stream,
                anthropic::AnthropicEncoder::new(req.client_model.clone(), request_id),
            ),
            Err(e) => error_response(&e, Dialect::Anthropic),
        }
    } else {
        match state.completion.collect(req).await {
            Ok(resp) => match anthropic::render_message(&resp, &request_id) {
                Ok(v) => Json(v).into_response(),
                Err(e) => error_response(&e, Dialect::Anthropic),
            },
            Err(e) => error_response(&e, Dialect::Anthropic),
        }
    }
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok"}))
}

async fn readyz(State(state): State<AppState>) -> Response {
    let ready = (state.credential_ready)();
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(serde_json::json!({"ready": ready}))).into_response()
}

async fn models_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&state, &headers, Dialect::OpenAI).await {
        return r;
    }
    let data: Vec<serde_json::Value> = CATALOG
        .iter()
        .map(|m| {
            serde_json::json!({
                "id": m.id, "object": "model", "created": 0, "owned_by": "muse-router"
            })
        })
        .collect();
    Json(serde_json::json!({"object": "list", "data": data})).into_response()
}

async fn get_response_rejected(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&state, &headers, Dialect::OpenAI).await {
        return r;
    }
    error_response(
        &DomainError::invalid(
            "GET /v1/responses/{id} is not supported: this router is stateless and does not store responses",
        ),
        Dialect::OpenAI,
    )
}

async fn count_tokens_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    if let Err(r) = guard(&state, &headers, Dialect::Anthropic).await {
        return r;
    }
    let input_tokens = anthropic::estimate_input_tokens(&body);
    Json(serde_json::json!({"input_tokens": input_tokens})).into_response()
}

fn anthropic_model_object(id: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "model",
        "id": id,
        "display_name": id,
        "created_at": "2026-01-01T00:00:00Z"
    })
}

async fn anthropic_models_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = guard(&state, &headers, Dialect::Anthropic).await {
        return r;
    }
    let data: Vec<serde_json::Value> = CATALOG
        .iter()
        .map(|m| anthropic_model_object(m.id))
        .collect();
    Json(serde_json::json!({
        "data": data,
        "has_more": false,
        "first_id": CATALOG.first().map(|m| m.id),
        "last_id": CATALOG.last().map(|m| m.id)
    }))
    .into_response()
}

async fn anthropic_model_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = guard(&state, &headers, Dialect::Anthropic).await {
        return r;
    }
    // Accept catalog names and client alias names (claude-* etc.) alike:
    // anything the model resolver accepts is a known model to this client.
    match model_alias::resolve(&id, state.completion.settings()) {
        Ok(_) => Json(anthropic_model_object(&id)).into_response(),
        Err(e) => error_response(&e, Dialect::Anthropic),
    }
}

pub fn build_router(state: AppState, max_body_bytes: usize) -> Router {
    use tower_http::limit::RequestBodyLimitLayer;
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/v1/models", get(models_handler))
        .route("/v1/models/{id}", get(models_handler))
        .route("/v1/responses", post(responses_handler))
        .route("/v1/responses/{id}", get(get_response_rejected))
        .route("/v1/chat/completions", post(chat_handler))
        .route("/v1/messages", post(anthropic_handler))
        .route("/v1/messages/count_tokens", post(count_tokens_handler))
        // `/anthropic` prefix mirror: set ANTHROPIC_BASE_URL=http://host:port/anthropic
        .route("/anthropic/v1/messages", post(anthropic_handler))
        .route(
            "/anthropic/v1/messages/count_tokens",
            post(count_tokens_handler),
        )
        .route("/anthropic/v1/models", get(anthropic_models_handler))
        .route("/anthropic/v1/models/{id}", get(anthropic_model_handler))
        .layer(RequestBodyLimitLayer::new(max_body_bytes))
        .with_state(state)
}
