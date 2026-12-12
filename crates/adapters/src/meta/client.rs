//! Meta upstream client: POST /responses (always streaming), parse SSE
//! Responses events into CanonicalEvent. Unknown events are ignored;
//! a stream ending without `response.completed` is an error.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{StreamExt, stream};
use muse_router_domain::{
    CanonicalEvent, CompletionRequest, CredentialProvider, DomainError, ModelProvider, StopReason,
    Usage,
};
use secrecy::ExposeSecret;

use super::payload;

pub const DEFAULT_BASE_URL: &str = "https://api.meta.ai/v1";

pub struct MetaClient {
    base_url: String,
    credential: Arc<dyn CredentialProvider>,
    http: reqwest::Client,
    idle_timeout: Duration,
}

impl MetaClient {
    pub fn new(
        base_url: impl Into<String>,
        credential: Arc<dyn CredentialProvider>,
        idle_timeout: Duration,
    ) -> Result<Self, DomainError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(660))
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| {
                DomainError::UpstreamUnavailable(format!("http client build failed: {e}"))
            })?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            credential,
            http,
            idle_timeout,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }
}

fn sanitize_upstream_error(status: u16, body: &str) -> DomainError {
    // Extract only the upstream error message/type; never forward raw bodies.
    let parsed: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let (msg, ty) = match &parsed {
        Some(v) => {
            let e = v.get("error").cloned().unwrap_or_else(|| v.clone());
            (
                e.get("message")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string()),
                e.get("type")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string()),
            )
        }
        None => (None, None),
    };
    let message = match status {
        403 => format!(
            "upstream rejected the request (403{}); a declared tool name or the model may be rejected by the subscription entitlement check",
            ty.as_deref().map(|t| format!(": {t}")).unwrap_or_default()
        ),
        429 => "upstream rate limit exceeded (429)".to_string(),
        _ => msg
            .filter(|m| !m.is_empty() && m.len() <= 300)
            .unwrap_or_else(|| format!("upstream returned status {status}")),
    };
    DomainError::Upstream {
        status,
        message,
        upstream_type: ty,
    }
}

#[derive(Default)]
struct ParserState {
    buffer: String,
    tool_args_seen: HashMap<String, bool>,
    current_tool_id: Option<String>,
    saw_completed: bool,
}

fn usage_of(v: &serde_json::Value) -> Option<Usage> {
    let u = v.get("usage")?;
    Some(Usage {
        input_tokens: u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
        output_tokens: u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
    })
}

/// Translate one upstream SSE data payload into canonical events.
fn translate(state: &mut ParserState, data: &str) -> Result<Vec<CanonicalEvent>, DomainError> {
    if data == "[DONE]" {
        return Ok(Vec::new());
    }
    let v: serde_json::Value = match serde_json::from_str(data) {
        Ok(v) => v,
        Err(_) => return Ok(Vec::new()), // ignore malformed non-event lines
    };
    let ty = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
    let mut out = Vec::new();
    match ty {
        "response.output_text.delta" => {
            if let Some(d) = v.get("delta").and_then(|x| x.as_str()) {
                out.push(CanonicalEvent::TextDelta {
                    text: d.to_string(),
                });
            }
        }
        "response.output_item.added" => {
            let item = v.get("item");
            if let Some(item) = item {
                match item.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                    "function_call" => {
                        let id = item
                            .get("call_id")
                            .and_then(|x| x.as_str())
                            .or_else(|| item.get("id").and_then(|x| x.as_str()))
                            .unwrap_or("")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        state.current_tool_id = Some(id.clone());
                        state.tool_args_seen.insert(id.clone(), false);
                        out.push(CanonicalEvent::ToolCallStart {
                            id,
                            name,
                            custom: false,
                        });
                    }
                    "reasoning" | "message" => {}
                    other => {
                        // Unknown output media/items: ignore on this path;
                        // dialect encoders decide (see spec media keluaran).
                        let _ = other;
                    }
                }
            }
        }
        "response.function_call_arguments.delta" => {
            if let Some(d) = v.get("delta").and_then(|x| x.as_str()) {
                if let Some(id) = &state.current_tool_id {
                    state.tool_args_seen.insert(id.clone(), true);
                }
                out.push(CanonicalEvent::ToolCallArgumentsDelta {
                    delta: d.to_string(),
                });
            }
        }
        "response.function_call_arguments.done" => {
            let args = v
                .get("arguments")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let id = state.current_tool_id.clone().unwrap_or_default();
            let seen = state.tool_args_seen.get(&id).copied().unwrap_or(false);
            if !seen && !args.is_empty() {
                out.push(CanonicalEvent::ToolCallArgumentsDelta { delta: args });
            }
        }
        "response.output_item.done" => {
            let item = v.get("item");
            if let Some(item) = item
                && item.get("type").and_then(|x| x.as_str()) == Some("function_call")
            {
                let id = item
                    .get("call_id")
                    .and_then(|x| x.as_str())
                    .or_else(|| item.get("id").and_then(|x| x.as_str()))
                    .unwrap_or("")
                    .to_string();
                let name = item
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let args = item
                    .get("arguments")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let seen = state.tool_args_seen.get(&id).copied().unwrap_or(false);
                if !seen && !args.is_empty() {
                    out.push(CanonicalEvent::ToolCallArgumentsDelta { delta: args });
                }
                out.push(CanonicalEvent::ToolCallDone {
                    id,
                    name,
                    arguments: String::new(),
                    custom: false,
                });
            }
        }
        "response.completed" | "response.incomplete" => {
            state.saw_completed = true;
            let resp = v
                .get("response")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let response_id = resp
                .get("id")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            let usage = usage_of(&resp);
            // Fallback: surface tool calls/text that only appear in completed output.
            if let Some(output) = resp.get("output").and_then(|x| x.as_array()) {
                for item in output {
                    match item.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                        "message" => {
                            // Text already streamed via deltas in the normal path.
                        }
                        "function_call" => {
                            let id = item
                                .get("call_id")
                                .and_then(|x| x.as_str())
                                .or_else(|| item.get("id").and_then(|x| x.as_str()))
                                .unwrap_or("")
                                .to_string();
                            if !state.tool_args_seen.contains_key(&id) {
                                let name = item
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let args = item
                                    .get("arguments")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                out.push(CanonicalEvent::ToolCallStart {
                                    id: id.clone(),
                                    name: name.clone(),
                                    custom: false,
                                });
                                if !args.is_empty() {
                                    out.push(CanonicalEvent::ToolCallArgumentsDelta {
                                        delta: args.clone(),
                                    });
                                }
                                out.push(CanonicalEvent::ToolCallDone {
                                    id,
                                    name,
                                    arguments: args,
                                    custom: false,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            let has_tool = out
                .iter()
                .any(|e| matches!(e, CanonicalEvent::ToolCallStart { .. }))
                || !state.tool_args_seen.is_empty();
            out.push(CanonicalEvent::MessageDone {
                response_id,
                usage,
                stop_reason: if has_tool {
                    StopReason::ToolUse
                } else {
                    StopReason::EndTurn
                },
            });
        }
        "response.failed" | "error" => {
            let msg = v
                .get("response")
                .and_then(|r| r.get("error"))
                .or_else(|| v.get("error"))
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("upstream stream failed")
                .to_string();
            return Err(DomainError::upstream(502, msg));
        }
        other if other.contains("reasoning") && v.get("delta").is_some() => {
            if let Some(d) = v.get("delta").and_then(|x| x.as_str()) {
                out.push(CanonicalEvent::ThinkingDelta {
                    text: d.to_string(),
                });
            }
        }
        _ => {} // unknown events ignored by design
    }
    Ok(out)
}

impl ModelProvider for MetaClient {
    fn stream<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> muse_router_domain::ports::BoxFuture<
        'a,
        Result<
            futures_util::stream::BoxStream<'static, Result<CanonicalEvent, DomainError>>,
            DomainError,
        >,
    > {
        Box::pin(async move {
            let api_key = self.credential.api_key().await?;
            let url = format!("{}/responses", self.base_url);
            let body = payload::build(req);
            let resp = self
                .http
                .post(&url)
                .header(
                    "Authorization",
                    format!("Bearer {}", api_key.expose_secret()),
                )
                .header("x-api-version", "1.0.0")
                .json(&body)
                .send()
                .await
                .map_err(|e| {
                    DomainError::UpstreamUnavailable(format!("upstream request failed: {e}"))
                })?;
            let status = resp.status();
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(sanitize_upstream_error(status.as_u16(), &text));
            }
            let idle = self.idle_timeout;
            let byte_stream = resp.bytes_stream();
            let state = ParserState::default();
            // try_unfold over (byte_stream, state, saw_end)
            let s = stream::try_unfold(
                (byte_stream, state, false),
                move |(mut src, mut st, done)| async move {
                    if done {
                        return Ok(None);
                    }
                    loop {
                        match tokio::time::timeout(idle, src.next()).await {
                            Err(_) => {
                                return Err(DomainError::UpstreamUnavailable(
                                    "upstream stream idle timeout".into(),
                                ));
                            }
                            Ok(None) => {
                                // EOF: flush a final line that may lack a trailing newline.
                                let rest = std::mem::take(&mut st.buffer);
                                let rest = rest.trim();
                                let mut events = Vec::new();
                                if let Some(data) = rest.strip_prefix("data:") {
                                    let data = data.trim();
                                    if !data.is_empty() {
                                        events.extend(translate(&mut st, data)?);
                                    }
                                }
                                if !events.is_empty() {
                                    return Ok(Some((events, (src, st, true))));
                                }
                                if st.saw_completed {
                                    return Ok(Some((Vec::new(), (src, st, true))));
                                }
                                return Err(DomainError::UpstreamUnavailable(
                                    "upstream stream ended without response.completed".into(),
                                ));
                            }
                            Ok(Some(Err(e))) => {
                                return Err(DomainError::UpstreamUnavailable(format!(
                                    "upstream stream read failed: {e}"
                                )));
                            }
                            Ok(Some(Ok(chunk))) => {
                                let text = String::from_utf8_lossy(&chunk);
                                st.buffer.push_str(&text);
                                // Extract complete SSE lines.
                                let mut events = Vec::new();
                                while let Some(pos) = st.buffer.find('\n') {
                                    let line: String = st.buffer.drain(..=pos).collect();
                                    let line = line.trim();
                                    if let Some(data) = line.strip_prefix("data:") {
                                        let data = data.trim();
                                        if data.is_empty() {
                                            continue;
                                        }
                                        events.extend(translate(&mut st, data)?);
                                    }
                                    // event:/id:/comments ignored
                                }
                                if !events.is_empty() {
                                    return Ok(Some((events, (src, st, false))));
                                }
                                // Need more bytes.
                                continue;
                            }
                        }
                    }
                },
            );
            // Flatten Vec<CanonicalEvent> into individual items; empty vec ends cleanly.
            let flat = s.flat_map(|res| match res {
                Ok(events) => stream::iter(events.into_iter().map(Ok)).left_stream(),
                Err(e) => stream::iter(vec![Err(e)]).right_stream(),
            });
            let boxed: futures_util::stream::BoxStream<
                'static,
                Result<CanonicalEvent, DomainError>,
            > = Box::pin(flat);
            Ok(boxed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translate_text_and_tool() {
        let mut st = ParserState::default();
        let evs = translate(&mut st, r#"{"type":"response.output_item.added","item":{"type":"function_call","call_id":"c1","name":"_bash"}}"#).unwrap();
        assert!(matches!(evs[0], CanonicalEvent::ToolCallStart { .. }));
        let evs = translate(
            &mut st,
            r#"{"type":"response.function_call_arguments.delta","delta":"{\"a\":1}"}"#,
        )
        .unwrap();
        assert!(matches!(
            evs[0],
            CanonicalEvent::ToolCallArgumentsDelta { .. }
        ));
        let evs = translate(&mut st, r#"{"type":"response.completed","response":{"id":"resp_1","usage":{"input_tokens":3,"output_tokens":4}}}"#).unwrap();
        assert!(matches!(
            evs.last().unwrap(),
            CanonicalEvent::MessageDone {
                stop_reason: StopReason::ToolUse,
                ..
            }
        ));
        assert!(st.saw_completed);
        // incomplete (e.g. max_output_tokens cut) still terminates the stream
        let mut st2 = ParserState::default();
        let evs = translate(
            &mut st2,
            r#"{"type":"response.incomplete","response":{"id":"resp_9","status":"incomplete","usage":{"input_tokens":1,"output_tokens":16}}}"#,
        )
        .unwrap();
        assert!(matches!(
            evs.last().unwrap(),
            CanonicalEvent::MessageDone { .. }
        ));
        assert!(st2.saw_completed);
        // unknown event ignored, malformed ignored
        assert!(
            translate(&mut st, r#"{"type":"something.else"}"#)
                .unwrap()
                .is_empty()
        );
        assert!(translate(&mut st, "not json").unwrap().is_empty());
    }

    #[test]
    fn sanitize_error_statuses() {
        let e = sanitize_upstream_error(
            403,
            r#"{"error":{"message":"client_attestation_denied","type":"x"}}"#,
        );
        assert!(e.to_string().contains("403"));
        let e = sanitize_upstream_error(429, "too much");
        assert!(e.to_string().contains("429"));
        let e = sanitize_upstream_error(400, r#"{"error":{"message":"bad tool_choice"}}"#);
        assert!(e.to_string().contains("bad tool_choice"));
    }
}
