use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use muse_router_adapters::credential::FileCredentialProvider;
use muse_router_adapters::meta::MetaClient;
use muse_router_application::{RouteCompletion, RouterSettings};
use muse_router_domain::CredentialProvider;
use muse_router_server::routes::{AppState, build_router};
use secrecy::SecretString;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TEXT_SSE: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hel\"}\n\n",
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"lo\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_up1\",\"usage\":{\"input_tokens\":5,\"output_tokens\":2}}}\n\n",
    "data: [DONE]\n\n",
);

const TOOL_SSE: &str = concat!(
    "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"_bash\",\"arguments\":\"\"}}\n\n",
    "data: {\"type\":\"response.function_call_arguments.delta\",\"delta\":\"{\\\"command\\\":\\\"ls\\\"}\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_up2\",\"usage\":{\"input_tokens\":7,\"output_tokens\":3}}}\n\n",
    "data: [DONE]\n\n",
);

async fn setup(upstream_body: &'static str) -> (MockServer, axum::Router) {
    let server = MockServer::start().await;
    let template = ResponseTemplate::new(200).set_body_raw(upstream_body, "text/event-stream");
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(template)
        .mount(&server)
        .await;
    let credential: Arc<dyn CredentialProvider> = Arc::new(FileCredentialProvider::from_file(
        std::path::Path::new("/nonexistent/credential.json"),
        Some("test-api-key".to_string()),
    ));
    let provider = Arc::new(
        MetaClient::new(server.uri(), credential.clone(), Duration::from_secs(5)).unwrap(),
    );
    let completion = Arc::new(RouteCompletion::new(provider, RouterSettings::default()));
    let state = AppState {
        completion,
        local_token: SecretString::from("localtok".to_string()),
        credential_ready: Arc::new(move || true),
        max_media_per_image: 10 * 1024 * 1024,
        max_media_total: 12 * 1024 * 1024,
    };
    (server, build_router(state, 16 * 1024 * 1024))
}

async fn call(
    app: axum::Router,
    uri: &str,
    body: serde_json::Value,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let resp = app
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn healthz_open_and_auth_enforced() {
    let (_upstream, app) = setup(TEXT_SSE).await;
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (status, body) = call(
        app,
        "/v1/chat/completions",
        serde_json::json!({"model": "muse-spark-1.3", "messages": [{"role": "user", "content": "hi"}]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("invalid_api_key"), "body={body}");
}

#[tokio::test]
async fn responses_non_stream_text_and_upstream_tool_prefix() {
    let (upstream, app) = setup(TOOL_SSE).await;
    let (status, body) = call(
        app,
        "/v1/responses",
        serde_json::json!({
            "model": "muse-spark-1.3-contributor",
            "input": "list files",
            "tools": [{"type": "function", "name": "bash", "parameters": {"type": "object"}}]
        }),
        Some("localtok"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let output = v["output"].as_array().unwrap();
    let fc = output
        .iter()
        .find(|i| i["type"] == "function_call")
        .expect("function_call in output");
    assert_eq!(fc["name"], "bash"); // original name restored
    assert_eq!(fc["call_id"], "call_1");

    // Upstream must have received the prefixed name and no tool_choice.
    let received = upstream.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    let up: serde_json::Value = serde_json::from_slice(&received[0].body).unwrap();
    assert_eq!(up["tools"][0]["name"], "_bash");
    assert!(
        up.get("tool_choice").is_none(),
        "tool_choice must be omitted upstream: {up}"
    );
    assert_eq!(up["model"], "muse-spark-1.3-contributor");
    let auth = received[0]
        .headers
        .get("authorization")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(auth, "Bearer test-api-key");
}

#[tokio::test]
async fn chat_stream_tool_call() {
    let (_upstream, app) = setup(TOOL_SSE).await;
    let (status, body) = call(
        app,
        "/v1/chat/completions",
        serde_json::json!({
            "model": "muse-spark-1.3",
            "stream": true,
            "messages": [{"role": "user", "content": "run ls"}],
            "tools": [{"type": "function", "function": {"name": "bash", "parameters": {"type": "object"}}}]
        }),
        Some("localtok"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(body.contains("chat.completion.chunk"), "body={body}");
    assert!(
        body.contains("\"name\":\"bash\"") || body.contains("\"name\": \"bash\""),
        "body={body}"
    );
    assert!(body.contains("tool_calls"), "body={body}");
    assert!(
        body.contains("finish_reason") && body.contains("tool_calls"),
        "body={body}"
    );
}

#[tokio::test]
async fn anthropic_non_stream_and_stream() {
    let (_upstream, app) = setup(TEXT_SSE).await;
    let (status, body) = call(
        app.clone(),
        "/v1/messages",
        serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 100,
            "messages": [{"role": "user", "content": "say hi"}]
        }),
        Some("localtok"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["type"], "message");
    assert_eq!(v["model"], "claude-sonnet-4-5"); // client alias echoed
    assert_eq!(v["content"][0]["text"], "Hello");
    assert_eq!(v["stop_reason"], "end_turn");

    let (_u2, app2) = setup(TEXT_SSE).await;
    let (status, body) = call(
        app2,
        "/v1/messages",
        serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 100,
            "stream": true,
            "messages": [{"role": "user", "content": "say hi"}]
        }),
        Some("localtok"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(body.contains("message_start"), "body={body}");
    assert!(body.contains("content_block_delta"), "body={body}");
    assert!(
        body.trim_end().ends_with("message_stop\"}") || body.contains("message_stop"),
        "body={body}"
    );
}

#[tokio::test]
async fn errors_model_image_and_shape() {
    let (upstream, app) = setup(TEXT_SSE).await;
    // unknown foreign model -> 404 OpenAI shape
    let (status, body) = call(
        app.clone(),
        "/v1/chat/completions",
        serde_json::json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]}),
        Some("localtok"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body={body}");
    assert!(body.contains("model_not_found"), "body={body}");

    // assetgen rejected
    let (status, _) = call(
        app.clone(),
        "/v1/responses",
        serde_json::json!({"model": "assetgen-nano-1.0", "input": "hi"}),
        Some("localtok"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // image on latest turn to ember (vision-capable) -> stays on ember upstream, image forwarded
    let png = {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend_from_slice(&[0u8; 16]);
        STANDARD.encode(v)
    };
    let (status, body) = call(
        app.clone(),
        "/v1/chat/completions",
        serde_json::json!({
            "model": "muse-ember-1.1",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "see"},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{png}")}}
            ]}]
        }),
        Some("localtok"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(body.contains("Hello"), "body={body}");
    let received = upstream.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    let up: serde_json::Value = serde_json::from_slice(&received[0].body).unwrap();
    assert_eq!(up["model"], "muse-ember-1.1");
    assert!(
        serde_json::to_string(&up).unwrap().contains("image_url"),
        "image must be forwarded to ember, not dropped: {up}"
    );

    // private IP image URL rejected
    let (status, body) = call(
        app,
        "/v1/chat/completions",
        serde_json::json!({
            "model": "muse-spark-1.3",
            "messages": [{"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": "http://127.0.0.1/x.png"}}
            ]}]
        }),
        Some("localtok"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={body}");
}

#[tokio::test]
async fn anthropic_prefix_models_and_count_tokens() {
    let (_upstream, app) = setup(TEXT_SSE).await;
    // /anthropic/v1/messages mirrors /v1/messages with claude alias echo
    let (status, body) = call(
        app.clone(),
        "/anthropic/v1/messages",
        serde_json::json!({
            "model": "claude-haiku-4-5",
            "max_tokens": 100,
            "messages": [{"role": "user", "content": "say hi"}]
        }),
        Some("localtok"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["model"], "claude-haiku-4-5");

    // Anthropic-shaped model list under the prefix
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/anthropic/v1/models")
                .header("x-api-key", "localtok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["data"][0]["type"], "model");
    assert!(
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "muse-ember-1.1")
    );

    // Single model lookup accepts claude alias names (model mapping)
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/anthropic/v1/models/claude-sonnet-4-5")
                .header("x-api-key", "localtok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["id"], "claude-sonnet-4-5");

    // count_tokens estimate (both prefixes)
    for uri in [
        "/v1/messages/count_tokens",
        "/anthropic/v1/messages/count_tokens",
    ] {
        let (status, body) = call(
            app.clone(),
            uri,
            serde_json::json!({
                "model": "claude-sonnet-4-5",
                "messages": [{"role": "user", "content": "hello world this is a longer message"}]
            }),
            Some("localtok"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "uri={uri} body={body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v["input_tokens"].as_u64().unwrap() >= 5, "body={body}");
    }
}

#[tokio::test]
async fn models_endpoint_lists_catalog() {
    let (_upstream, app) = setup(TEXT_SSE).await;
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("authorization", "Bearer localtok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let ids: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"muse-spark-1.3-contributor"), "{ids:?}");
    assert!(ids.contains(&"muse-ember-1.1"), "{ids:?}");
}
