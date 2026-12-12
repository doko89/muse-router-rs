//! Anthropic Messages inbound/outbound.
use muse_router_domain::{
    CompletionRequest, CompletionResponse, ContentPart, DomainError, Effort, ImageDetail, Message,
    Role, StopReason, ToolChoice, ToolDef,
};
use serde_json::{Value, json};

use super::media::{self, MediaBudget};
use super::{invalid, opt_str};

/// Rough input-token estimate for `POST /v1/messages/count_tokens`:
/// total text bytes across the request body divided by 4 (characters per
/// token heuristic). Deliberately approximate; the router never tokenizes.
pub fn estimate_input_tokens(body: &Value) -> u64 {
    fn collect(v: &Value, total: &mut usize) {
        match v {
            Value::String(s) => *total += s.len(),
            Value::Array(items) => items.iter().for_each(|i| collect(i, total)),
            Value::Object(map) => map.values().for_each(|i| collect(i, total)),
            _ => {}
        }
    }
    let mut total = 0usize;
    for key in ["system", "messages", "tools"] {
        if let Some(v) = body.get(key) {
            collect(v, &mut total);
        }
    }
    (total as u64).div_ceil(4)
}

/// Map Anthropic thinking budget to canonical effort (single documented place).
pub fn effort_from_thinking_budget(budget: i64) -> Result<Effort, DomainError> {
    if budget <= 0 {
        return invalid("thinking.budget_tokens must be a positive number");
    }
    Ok(match budget {
        0..=1023 => Effort::Low,
        1024..=8191 => Effort::Medium,
        8192..=32767 => Effort::High,
        _ => Effort::XHigh,
    })
}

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
    req.max_output_tokens = body
        .get("max_tokens")
        .and_then(|v| v.as_u64())
        .map(|n| n.min(u32::MAX as u64) as u32);

    // system: string or array of text blocks
    match body.get("system") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => req.instructions.push(s.clone()),
        Some(Value::Array(blocks)) => {
            for b in blocks {
                if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                    req.instructions.push(
                        b.get("text")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    );
                } else {
                    return invalid("system blocks must be text blocks");
                }
            }
        }
        Some(_) => return invalid("system must be a string or array of text blocks"),
    }

    // thinking
    if let Some(t) = body.get("thinking") {
        let ty = t.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match ty {
            "disabled" => {}
            "enabled" => {
                let b = t
                    .get("budget_tokens")
                    .and_then(|v| v.as_i64())
                    .ok_or_else(|| {
                        DomainError::invalid("thinking.budget_tokens must be a positive number")
                    })?;
                req.effort = effort_from_thinking_budget(b)?;
            }
            "adaptive" => req.effort = Effort::High,
            other => return invalid(format!("unknown thinking type '{other}'")),
        }
    }

    if let Some(tools) = body.get("tools").and_then(|v| v.as_array()) {
        for t in tools {
            let name = t
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| DomainError::invalid("tool is missing 'name'"))?
                .to_string();
            req.tools.push(ToolDef {
                name,
                custom: false,
                description: opt_str(t, "description"),
                schema: t
                    .get("input_schema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
                strict: None,
            });
        }
    }

    if let Some(tc) = body.get("tool_choice") {
        let ty = tc.get("type").and_then(|v| v.as_str()).unwrap_or("");
        req.tool_choice = match ty {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "any" => ToolChoice::Required,
            "tool" => ToolChoice::Named(
                tc.get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            ),
            other => return invalid(format!("unknown tool_choice type '{other}'")),
        };
    }

    let messages = body
        .get("messages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| DomainError::invalid("missing 'messages' array"))?;
    for m in messages {
        parse_message(m, &mut req, budget)?;
    }
    Ok(req)
}

fn parse_message(
    m: &Value,
    req: &mut CompletionRequest,
    budget: &mut MediaBudget,
) -> Result<(), DomainError> {
    let role_s = m.get("role").and_then(|v| v.as_str()).unwrap_or("");
    // Claude Code may embed system/developer messages inside `messages`
    // (e.g. mid-conversation reminders). Fold their text into instructions.
    if matches!(role_s, "system" | "developer") {
        for part in parse_content(m.get("content"), budget)? {
            match part {
                ContentPart::Text { text } => req.instructions.push(text),
                _other => {
                    return invalid("system/developer messages may only contain text");
                }
            }
        }
        return Ok(());
    }
    let role = match role_s {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        other => return invalid(format!("unsupported Anthropic role '{other}'")),
    };
    let parts = parse_content(m.get("content"), budget)?;
    req.messages.push(Message::new(role, parts));
    Ok(())
}

fn parse_content(
    v: Option<&Value>,
    budget: &mut MediaBudget,
) -> Result<Vec<ContentPart>, DomainError> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(vec![ContentPart::text(s.clone())]),
        Some(Value::Array(blocks)) => {
            let mut out = Vec::new();
            for b in blocks {
                out.push(parse_block(b, budget)?);
            }
            Ok(out)
        }
        Some(_) => invalid("content must be a string or array of blocks"),
    }
}

fn parse_block(b: &Value, budget: &mut MediaBudget) -> Result<ContentPart, DomainError> {
    let ty = b.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "text" => Ok(ContentPart::text(
            b.get("text").and_then(|v| v.as_str()).unwrap_or(""),
        )),
        "image" => {
            let src = b
                .get("source")
                .ok_or_else(|| DomainError::invalid("image block is missing 'source'"))?;
            let sty = src.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let source = match sty {
                "base64" => {
                    let mt = src.get("media_type").and_then(|v| v.as_str()).unwrap_or("");
                    let data = src.get("data").and_then(|v| v.as_str()).unwrap_or("");
                    media::validate_inline(mt, data, budget)?
                }
                "url" => {
                    let url = src.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    media::validate_url(url)?
                }
                "file" => {
                    return Err(DomainError::unsupported(
                        "Anthropic file image sources (file_id) are not supported in the Meta namespace; send base64 or a url image instead",
                    ));
                }
                other => return invalid(format!("unknown image source type '{other}'")),
            };
            Ok(ContentPart::Image {
                source,
                detail: ImageDetail::Auto,
            })
        }
        "document" => Err(DomainError::unsupported(
            "document blocks are not supported; send text or a JPEG/PNG/GIF/WebP image instead",
        )),
        "tool_use" => {
            let id = b
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = b
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
            let arguments = serde_json::to_string(&input).unwrap_or_default();
            Ok(ContentPart::ToolCall {
                id,
                name,
                arguments,
            })
        }
        "tool_result" => {
            let call_id = b
                .get("tool_use_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let content = parse_tool_result_content(b.get("content"), budget)?;
            Ok(ContentPart::ToolResult { call_id, content })
        }
        "thinking" => Ok(ContentPart::Thinking {
            text: b
                .get("thinking")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            signature: opt_str(b, "signature"),
        }),
        "redacted_thinking" => Ok(ContentPart::Thinking {
            // Opaque encrypted content has no upstream form; keep it empty
            // (the payload builder drops empty thinking) instead of failing.
            text: String::new(),
            signature: opt_str(b, "data"),
        }),
        other => invalid(format!(
            "unsupported Anthropic content block type '{other}'"
        )),
    }
}

fn parse_tool_result_content(
    v: Option<&Value>,
    budget: &mut MediaBudget,
) -> Result<Vec<ContentPart>, DomainError> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(vec![ContentPart::text(s.clone())]),
        Some(Value::Array(blocks)) => {
            let mut out = Vec::new();
            for b in blocks {
                let ty = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
                match ty {
                    "text" => out.push(ContentPart::text(
                        b.get("text").and_then(|x| x.as_str()).unwrap_or(""),
                    )),
                    "image" => out.push(parse_block(b, budget)?),
                    other => {
                        return Err(DomainError::unsupported(format!(
                            "unsupported tool_result block type '{other}'"
                        )));
                    }
                }
            }
            Ok(out)
        }
        Some(_) => invalid("tool_result content must be a string or array of blocks"),
    }
}

// ---- outbound ----

pub fn arguments_to_object(arguments: &str) -> Result<Value, DomainError> {
    if arguments.trim().is_empty() {
        return Ok(json!({}));
    }
    let v: Value = serde_json::from_str(arguments)
        .map_err(|_| DomainError::invalid("tool call arguments are not valid JSON"))?;
    if !v.is_object() {
        return Err(DomainError::invalid(
            "tool call arguments are not a JSON object",
        ));
    }
    Ok(v)
}

pub fn render_message(resp: &CompletionResponse, request_id: &str) -> Result<Value, DomainError> {
    let mut content: Vec<Value> = Vec::new();
    if !resp.thinking.is_empty() {
        content.push(json!({"type": "thinking", "thinking": resp.thinking, "signature": ""}));
    }
    if !resp.text.is_empty() || resp.tool_calls.is_empty() {
        content.push(json!({"type": "text", "text": resp.text}));
    }
    for tc in &resp.tool_calls {
        content.push(json!({
            "type": "tool_use", "id": tc.id, "name": tc.name,
            "input": arguments_to_object(&tc.arguments)?
        }));
    }
    let stop = match resp.stop_reason {
        StopReason::ToolUse => "tool_use",
        StopReason::EndTurn => "end_turn",
    };
    Ok(json!({
        "id": format!("msg_{request_id}"),
        "type": "message",
        "role": "assistant",
        "model": resp.model_echo,
        "content": content,
        "stop_reason": stop,
        "stop_sequence": null,
        "usage": resp.usage.map(|u| json!({"input_tokens": u.input_tokens, "output_tokens": u.output_tokens}))
    }))
}

#[derive(Default)]
pub struct AnthropicEncoder {
    pub model_echo: String,
    pub request_id: String,
    started: bool,
    block_index: i64,
    block_open: Option<BlockKind>,
    current_tool_id: String,
    finished: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum BlockKind {
    Text,
    Thinking,
    Tool,
}

fn frame(event: &str, data: &Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        serde_json::to_string(data).unwrap_or_default()
    )
}

impl AnthropicEncoder {
    pub fn new(model_echo: String, request_id: String) -> Self {
        Self {
            model_echo,
            request_id,
            ..Default::default()
        }
    }

    fn open_block(&mut self, out: &mut Vec<String>, kind: BlockKind, start: Value) {
        let idx = self.block_index;
        self.block_open = Some(kind);
        out.push(frame(
            "content_block_start",
            &json!({
                "type": "content_block_start", "index": idx, "content_block": start
            }),
        ));
    }

    fn close_block(&mut self, out: &mut Vec<String>) {
        if self.block_open.is_some() {
            out.push(frame(
                "content_block_stop",
                &json!({
                    "type": "content_block_stop", "index": self.block_index
                }),
            ));
            self.block_open = None;
            self.block_index += 1;
        }
    }

    pub fn encode(&mut self, ev: &muse_router_domain::CanonicalEvent) -> Vec<String> {
        use muse_router_domain::CanonicalEvent as E;
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            out.push(frame("message_start", &json!({
                "type": "message_start",
                "message": {
                    "id": format!("msg_{}", self.request_id), "type": "message", "role": "assistant",
                    "model": self.model_echo, "content": [], "stop_reason": null, "stop_sequence": null,
                    "usage": { "input_tokens": 0, "output_tokens": 0 }
                }
            })));
            out.push(frame("ping", &json!({"type": "ping"})));
        }
        match ev {
            E::ThinkingDelta { text } => {
                if self.block_open != Some(BlockKind::Thinking) {
                    self.close_block(&mut out);
                    self.open_block(
                        &mut out,
                        BlockKind::Thinking,
                        json!({"type": "thinking", "thinking": "", "signature": ""}),
                    );
                }
                out.push(frame(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta", "index": self.block_index,
                        "delta": { "type": "thinking_delta", "thinking": text }
                    }),
                ));
            }
            E::TextDelta { text } => {
                if self.block_open != Some(BlockKind::Text) {
                    self.close_block(&mut out);
                    self.open_block(
                        &mut out,
                        BlockKind::Text,
                        json!({"type": "text", "text": ""}),
                    );
                }
                out.push(frame(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta", "index": self.block_index,
                        "delta": { "type": "text_delta", "text": text }
                    }),
                ));
            }
            E::ToolCallStart { id, name, .. } => {
                self.close_block(&mut out);
                self.current_tool_id = id.clone();
                self.open_block(
                    &mut out,
                    BlockKind::Tool,
                    json!({"type": "tool_use", "id": id, "name": name, "input": {}}),
                );
            }
            E::ToolCallArgumentsDelta { delta } => {
                out.push(frame(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta", "index": self.block_index,
                        "delta": { "type": "input_json_delta", "partial_json": delta }
                    }),
                ));
            }
            E::ToolCallDone { .. } => {}
            E::MessageDone {
                usage, stop_reason, ..
            } => {
                if self.finished {
                    return out;
                }
                self.finished = true;
                self.close_block(&mut out);
                let stop = match stop_reason {
                    StopReason::ToolUse => "tool_use",
                    StopReason::EndTurn => "end_turn",
                };
                out.push(frame("message_delta", &json!({
                    "type": "message_delta",
                    "delta": { "stop_reason": stop, "stop_sequence": null },
                    "usage": usage.map(|u| json!({"input_tokens": u.input_tokens, "output_tokens": u.output_tokens}))
                })));
                out.push(frame("message_stop", &json!({"type": "message_stop"})));
            }
        }
        out
    }

    pub fn encode_error(&mut self, err: &DomainError) -> Vec<String> {
        let (_, body) = super::error_render::render(err, super::error_render::Dialect::Anthropic);
        vec![frame("error", &body)]
    }

    pub fn finish(&mut self) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut out = Vec::new();
        self.close_block(&mut out);
        out.push(frame("message_delta", &json!({
            "type": "message_delta", "delta": { "stop_reason": "end_turn", "stop_sequence": null }, "usage": null
        })));
        out.push(frame("message_stop", &json!({"type": "message_stop"})));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muse_router_domain::CanonicalEvent as E;

    #[test]
    fn budget_buckets() {
        assert_eq!(effort_from_thinking_budget(100).unwrap(), Effort::Low);
        assert_eq!(effort_from_thinking_budget(4096).unwrap(), Effort::Medium);
        assert_eq!(effort_from_thinking_budget(16000).unwrap(), Effort::High);
        assert_eq!(effort_from_thinking_budget(100000).unwrap(), Effort::XHigh);
        assert!(effort_from_thinking_budget(0).is_err());
        assert!(effort_from_thinking_budget(-5).is_err());
    }

    #[test]
    fn parse_messages_with_tool_round_trip() {
        let body = json!({
            "model": "claude-sonnet-4-5",
            "system": "be brief",
            "max_tokens": 1000,
            "thinking": {"type": "enabled", "budget_tokens": 4096},
            "messages": [
                {"role": "user", "content": "run"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "out.txt"}]}
            ],
            "tools": [{"name": "Bash", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "any"}
        });
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let req = parse_request(&body, &mut b).unwrap();
        assert_eq!(req.instructions, vec!["be brief".to_string()]);
        assert_eq!(req.effort, Effort::Medium);
        assert_eq!(req.tool_choice, ToolChoice::Required);
        match &req.messages[2].parts[0] {
            ContentPart::ToolResult { call_id, content } => {
                assert_eq!(call_id, "toolu_1");
                assert_eq!(content[0], ContentPart::text("out.txt"));
            }
            other => panic!("expected tool result {other:?}"),
        }
    }

    #[test]
    fn system_role_message_folds_into_instructions() {
        // Claude Code embeds system messages inside `messages`; they must not 400.
        let body = json!({
            "model": "claude-sonnet-4-5",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "system", "content": [{"type": "text", "text": "mid reminder"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "hello"}]},
                {"role": "user", "content": "again"}
            ]
        });
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let req = parse_request(&body, &mut b).unwrap();
        assert_eq!(req.instructions, vec!["mid reminder".to_string()]);
        assert_eq!(req.messages.len(), 3);
        // redacted_thinking replay must not fail either
        let body = json!({
            "model": "claude-sonnet-4-5",
            "messages": [
                {"role": "assistant", "content": [{"type": "redacted_thinking", "data": "xyz"}, {"type": "text", "text": "hi"}]},
                {"role": "user", "content": "next"}
            ]
        });
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        assert!(parse_request(&body, &mut b).is_ok());
    }

    #[test]
    fn encoder_event_order() {
        let mut enc = AnthropicEncoder::new("m".into(), "t".into());
        let mut all = Vec::new();
        all.extend(enc.encode(&E::TextDelta { text: "hi".into() }));
        all.extend(enc.encode(&E::MessageDone {
            response_id: None,
            usage: None,
            stop_reason: StopReason::EndTurn,
        }));
        assert!(all[0].contains("message_start"));
        assert!(all.iter().any(|s| s.contains("content_block_start")));
        assert!(all.last().unwrap().contains("message_stop"));
        // invalid arguments -> error, empty -> {}
        assert!(arguments_to_object("not json").is_err());
        assert_eq!(arguments_to_object("").unwrap(), json!({}));
    }
}
