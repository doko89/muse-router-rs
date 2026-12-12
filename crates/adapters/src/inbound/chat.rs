//! OpenAI Chat Completions inbound/outbound.
use muse_router_domain::{
    CompletionRequest, CompletionResponse, ContentPart, DomainError, Effort, Message, Role,
    StopReason, ToolChoice, ToolDef,
};
use serde_json::{Value, json};

use super::media::{self, MediaBudget};
use super::{invalid, opt_str};

pub fn parse_request(
    body: &Value,
    budget: &mut MediaBudget,
) -> Result<CompletionRequest, DomainError> {
    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut req = CompletionRequest::new(model);
    req.stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    req.parallel_tool_calls = body.get("parallel_tool_calls").and_then(|v| v.as_bool());
    req.max_output_tokens = body
        .get("max_completion_tokens")
        .or_else(|| body.get("max_tokens"))
        .and_then(|v| v.as_u64())
        .map(|n| n.min(u32::MAX as u64) as u32);
    if let Some(e) = body.get("reasoning_effort").and_then(|v| v.as_str()) {
        req.effort = Effort::parse(e)
            .ok_or_else(|| DomainError::invalid(format!("unknown reasoning_effort '{e}'")))?;
    }
    if let Some(tools) = body.get("tools").and_then(|v| v.as_array()) {
        for t in tools {
            req.tools.push(parse_tool(t)?);
        }
    }
    req.tool_choice = parse_tool_choice(body.get("tool_choice"))?;

    let messages = body
        .get("messages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| DomainError::invalid("missing 'messages' array"))?;
    for m in messages {
        parse_message(m, &mut req, budget)?;
    }
    Ok(req)
}

fn parse_tool(t: &Value) -> Result<ToolDef, DomainError> {
    let ty = t.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if ty != "function" {
        return invalid(format!(
            "unsupported tool type '{ty}'; only function tools are supported"
        ));
    }
    let f = t
        .get("function")
        .ok_or_else(|| DomainError::invalid("function tool is missing 'function'"))?;
    let name = f
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| DomainError::invalid("function tool is missing 'name'"))?
        .to_string();
    Ok(ToolDef {
        name,
        custom: false,
        description: opt_str(f, "description"),
        schema: f
            .get("parameters")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object"})),
        strict: f.get("strict").and_then(|v| v.as_bool()),
    })
}

fn parse_tool_choice(v: Option<&Value>) -> Result<ToolChoice, DomainError> {
    let Some(v) = v else {
        return Ok(ToolChoice::Auto);
    };
    match v {
        Value::String(s) => Ok(match s.as_str() {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "required" => ToolChoice::Required,
            other => ToolChoice::Named(other.to_string()),
        }),
        Value::Object(_) => {
            let ty = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
            if ty == "function" {
                let name = v
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                Ok(ToolChoice::Named(name.to_string()))
            } else {
                invalid("invalid tool_choice object")
            }
        }
        _ => invalid("invalid tool_choice"),
    }
}

fn parse_message(
    m: &Value,
    req: &mut CompletionRequest,
    budget: &mut MediaBudget,
) -> Result<(), DomainError> {
    let role_s = m.get("role").and_then(|v| v.as_str()).unwrap_or("");
    // Assistant tool_calls (replay)
    let mut parts: Vec<ContentPart> = Vec::new();
    if let Some(calls) = m.get("tool_calls").and_then(|v| v.as_array()) {
        for c in calls {
            let f = c.get("function");
            let name = f
                .and_then(|x| x.get("name"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let arguments = f
                .and_then(|x| x.get("arguments"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let id = c
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            parts.push(ContentPart::ToolCall {
                id,
                name,
                arguments,
            });
        }
    }
    let content_parts = parse_content(m.get("content"), budget)?;
    // Chat tool messages: role=tool with tool_call_id contribute a ToolResult.
    if role_s == "tool" {
        let call_id = m
            .get("tool_call_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut all = vec![ContentPart::ToolResult {
            call_id,
            content: content_parts,
        }];
        all.extend(parts);
        req.messages.push(Message::new(Role::ToolResult, all));
        return Ok(());
    }
    parts.extend(content_parts);
    match role_s {
        "system" | "developer" => {
            for p in &parts {
                if let ContentPart::Text { text } = p {
                    req.instructions.push(text.clone());
                } else {
                    return invalid("system/developer messages may only contain text");
                }
            }
        }
        "assistant" => req.messages.push(Message::new(Role::Assistant, parts)),
        "user" => req.messages.push(Message::new(Role::User, parts)),
        other => return invalid(format!("unsupported message role '{other}'")),
    }
    Ok(())
}

fn parse_content(
    v: Option<&Value>,
    budget: &mut MediaBudget,
) -> Result<Vec<ContentPart>, DomainError> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(vec![ContentPart::text(s.clone())]),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for it in items {
                let ty = it.get("type").and_then(|x| x.as_str()).unwrap_or("");
                match ty {
                    "text" => out.push(ContentPart::text(
                        it.get("text").and_then(|x| x.as_str()).unwrap_or(""),
                    )),
                    "image_url" => {
                        let iu = it.get("image_url").ok_or_else(|| {
                            DomainError::invalid("image_url part is missing 'image_url'")
                        })?;
                        let url = iu
                            .get("url")
                            .and_then(|x| x.as_str())
                            .ok_or_else(|| DomainError::invalid("image_url is missing 'url'"))?;
                        let detail_raw = iu.get("detail").and_then(|x| x.as_str());
                        if detail_raw == Some("original") {
                            return invalid(
                                "image_url detail 'original' is not a valid Chat Completions value",
                            );
                        }
                        let source = media::normalize_url_or_data_uri(url, budget)?;
                        let detail = media::normalize_detail(detail_raw)?;
                        out.push(ContentPart::Image { source, detail });
                    }
                    "input_audio" | "file" => {
                        return Err(DomainError::unsupported(format!(
                            "Chat Completions part type '{ty}' is not supported; send a JPEG/PNG/GIF/WebP image_url or text instead"
                        )));
                    }
                    other => {
                        return invalid(format!(
                            "unsupported Chat Completions content part type '{other}'"
                        ));
                    }
                }
            }
            Ok(out)
        }
        Some(_) => invalid("message content must be a string or array"),
    }
}

// ---- outbound ----

pub fn render_completion(resp: &CompletionResponse, request_id: &str) -> Value {
    let finish = match resp.stop_reason {
        StopReason::ToolUse => "tool_calls",
        StopReason::EndTurn => "stop",
    };
    let mut message = json!({"role": "assistant", "content": resp.text});
    if !resp.tool_calls.is_empty() {
        message["content"] = Value::Null;
        message["tool_calls"] = Value::Array(
            resp.tool_calls
                .iter()
                .map(|tc| {
                    json!({
                        "id": tc.id, "type": "function",
                        "function": { "name": tc.name, "arguments": tc.arguments }
                    })
                })
                .collect(),
        );
    }
    json!({
        "id": format!("chatcmpl-{request_id}"),
        "object": "chat.completion",
        "created": 0,
        "model": resp.model_echo,
        "choices": [{ "index": 0, "message": message, "finish_reason": finish }],
        "usage": resp.usage.map(|u| json!({
            "prompt_tokens": u.input_tokens, "completion_tokens": u.output_tokens, "total_tokens": u.total()
        }))
    })
}

#[derive(Default)]
pub struct ChatEncoder {
    pub model_echo: String,
    pub request_id: String,
    started: bool,
    tool_index: i64,
    current_tool_id: Option<String>,
    finished: bool,
}

fn frame(data: &Value) -> String {
    format!(
        "data: {}\n\n",
        serde_json::to_string(data).unwrap_or_default()
    )
}

impl ChatEncoder {
    pub fn new(model_echo: String, request_id: String) -> Self {
        Self {
            model_echo,
            request_id,
            ..Default::default()
        }
    }

    fn chunk(&self, delta: Value, finish: Option<&str>) -> String {
        frame(&json!({
            "id": format!("chatcmpl-{}", self.request_id),
            "object": "chat.completion.chunk",
            "created": 0,
            "model": self.model_echo,
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }]
        }))
    }

    pub fn encode(&mut self, ev: &muse_router_domain::CanonicalEvent) -> Vec<String> {
        use muse_router_domain::CanonicalEvent as E;
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            out.push(self.chunk(json!({"role": "assistant", "content": ""}), None));
        }
        match ev {
            // Reasoning text has no standard Chat home: drop it (never into content).
            E::ThinkingDelta { .. } => {}
            E::TextDelta { text } => out.push(self.chunk(json!({"content": text}), None)),
            E::ToolCallStart { id, name, .. } => {
                self.current_tool_id = Some(id.clone());
                out.push(self.chunk(json!({
                    "tool_calls": [{ "index": self.tool_index, "id": id, "type": "function", "function": { "name": name, "arguments": "" } }]
                }), None));
            }
            E::ToolCallArgumentsDelta { delta } => {
                out.push(self.chunk(json!({
                    "tool_calls": [{ "index": self.tool_index, "function": { "arguments": delta } }]
                }), None));
            }
            E::ToolCallDone { id, name, .. } => {
                if self.current_tool_id.as_deref() != Some(id.as_str()) {
                    out.push(self.chunk(json!({
                        "tool_calls": [{ "index": self.tool_index, "id": id, "type": "function", "function": { "name": name, "arguments": "" } }]
                    }), None));
                    self.current_tool_id = Some(id.clone());
                }
            }
            E::MessageDone {
                usage, stop_reason, ..
            } => {
                if self.finished {
                    return out;
                }
                self.finished = true;
                let finish = match stop_reason {
                    StopReason::ToolUse => "tool_calls",
                    StopReason::EndTurn => "stop",
                };
                out.push(self.chunk(json!({}), Some(finish)));
                if let Some(u) = usage {
                    out.push(frame(&json!({
                        "id": format!("chatcmpl-{}", self.request_id),
                        "object": "chat.completion.chunk", "created": 0, "model": self.model_echo,
                        "choices": [],
                        "usage": { "prompt_tokens": u.input_tokens, "completion_tokens": u.output_tokens, "total_tokens": u.total() }
                    })));
                }
            }
        }
        out
    }

    pub fn encode_error(&mut self, err: &DomainError) -> Vec<String> {
        let (_, body) = super::error_render::render(err, super::error_render::Dialect::OpenAI);
        vec![frame(&body)]
    }

    pub fn finish(&mut self) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        vec![
            self.chunk(json!({}), Some("stop")),
            frame(&json!({"__done": true})),
        ]
        .into_iter()
        .filter(|s| !s.contains("__done"))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muse_router_domain::CanonicalEvent as E;

    #[test]
    fn parse_chat_with_tool_replay() {
        let body = json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "run it"},
                {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"}
            ],
            "tools": [{"type": "function", "function": {"name": "bash", "parameters": {"type": "object"}}}],
            "reasoning_effort": "low"
        });
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let req = parse_request(&body, &mut b).unwrap();
        assert_eq!(req.instructions, vec!["be brief".to_string()]);
        assert_eq!(req.messages.len(), 3);
        assert_eq!(req.effort, Effort::Low);
        match &req.messages[1].parts[0] {
            ContentPart::ToolCall { name, .. } => assert_eq!(name, "bash"),
            other => panic!("expected tool call, got {other:?}"),
        }
    }

    #[test]
    fn stream_tool_delta_shape() {
        let mut enc = ChatEncoder::new("m".into(), "t".into());
        let f = enc.encode(&E::ToolCallStart {
            id: "c1".into(),
            name: "bash".into(),
            custom: false,
        });
        assert!(f.iter().any(|s| s.contains("tool_calls")));
        let f = enc.encode(&E::TextDelta { text: "x".into() });
        assert!(
            f.iter()
                .any(|s| s.contains("\"content\":\"x\"") || s.contains("\"content\": \"x\""))
        );
    }
}
