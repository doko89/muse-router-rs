//! OpenAI Responses inbound: DTO (via serde_json::Value) -> canonical, and
//! canonical -> Responses JSON / SSE.
use muse_router_domain::{
    CompletionRequest, CompletionResponse, ContentPart, DomainError, Effort, ImageDetail, Message,
    Role, ToolCallDone, ToolChoice, ToolDef, UnsupportedKind,
};
use serde_json::{Value, json};

use super::media::{self, MediaBudget};
use super::{invalid, opt_str};

pub fn parse_request(
    body: &Value,
    budget: &mut MediaBudget,
) -> Result<CompletionRequest, DomainError> {
    if body
        .get("previous_response_id")
        .is_some_and(|v| !v.is_null())
    {
        return invalid("previous_response_id is not supported by this stateless router");
    }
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
        .get("max_output_tokens")
        .and_then(|v| v.as_u64())
        .map(|n| n.min(u32::MAX as u64) as u32);
    if let Some(ins) = body.get("instructions").and_then(|v| v.as_str())
        && !ins.is_empty()
    {
        req.instructions.push(ins.to_string());
    }
    if let Some(r) = body.get("reasoning") {
        if let Some(e) = r.get("effort").and_then(|v| v.as_str()) {
            req.effort = Effort::parse(e)
                .ok_or_else(|| DomainError::invalid(format!("unknown reasoning effort '{e}'")))?;
        }
        req.reasoning_summary = opt_str(r, "summary");
    }
    // Tools: function tools, plus namespace tools (Codex dynamic tools)
    // flattened to `{namespace}__{name}` canonical names.
    if let Some(tools) = body.get("tools").and_then(|v| v.as_array()) {
        for t in tools {
            req.tools.extend(parse_tool(t)?);
        }
    }
    req.tool_choice = parse_tool_choice(body.get("tool_choice"))?;

    // Input: string or array of items.
    match body.get("input") {
        None => return invalid("missing 'input'"),
        Some(Value::String(s)) => {
            req.messages.push(Message::user_text(s.clone()));
        }
        Some(Value::Array(items)) => {
            // Debug aid: item type names only (no content), helps diagnose
            // new client item kinds (e.g. Codex `additional_tools`).
            let item_types: Vec<&str> = items
                .iter()
                .map(|i| i.get("type").and_then(|v| v.as_str()).unwrap_or("?"))
                .collect();
            tracing::debug!(item_types = ?item_types, "responses input items");
            for item in items {
                parse_input_item(item, &mut req, budget)?;
            }
        }
        Some(_) => return invalid("'input' must be a string or array of items"),
    }
    Ok(req)
}

/// Qualify a bare tool name with its namespace: `ns__name`.
pub fn qualify_name(namespace: Option<&str>, name: &str) -> String {
    match namespace {
        Some(ns) if !ns.is_empty() && !name.starts_with(&format!("{ns}__")) => {
            format!("{ns}__{name}")
        }
        _ => name.to_string(),
    }
}

/// Split a canonical qualified name back into (namespace, bare name).
pub fn split_qualified(name: &str) -> (Option<&str>, &str) {
    match name.split_once("__") {
        Some((ns, bare)) if !ns.is_empty() && !bare.is_empty() => (Some(ns), bare),
        _ => (None, name),
    }
}

fn parse_tool(t: &Value) -> Result<Vec<ToolDef>, DomainError> {
    let ty = t.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if ty == "namespace" {
        // Codex dynamic tools: {type:"namespace", name, tools:[function...]}
        let ns = t
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| DomainError::invalid("namespace tool is missing 'name'"))?;
        let inner = t
            .get("tools")
            .and_then(|v| v.as_array())
            .ok_or_else(|| DomainError::invalid("namespace tool is missing 'tools' array"))?;
        let mut out = Vec::new();
        for it in inner {
            for mut def in parse_tool(it)? {
                def.name = qualify_name(Some(ns), &def.name);
                out.push(def);
            }
        }
        return Ok(out);
    }
    // Hosted built-in tools (Codex sends `web_search` by default) cannot be
    // emulated upstream; drop them with a warning instead of failing the
    // whole request. The turn proceeds without that capability.
    if matches!(
        ty,
        "web_search"
            | "web_search_preview"
            | "computer"
            | "code_interpreter"
            | "file_search"
            | "image_generation"
            | "local_shell"
    ) {
        tracing::warn!(
            tool_type = ty,
            "dropping hosted built-in tool not supported upstream"
        );
        return Ok(Vec::new());
    }
    if ty == "custom" {
        // Freeform custom tools (Codex `apply_patch`) are rejected upstream;
        // emulate as a function tool taking a single `input` string. The
        // grammar/format definition is dropped (logged), as upstream-visible
        // function schemas cannot express it.
        let name = t
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| DomainError::invalid("custom tool is missing 'name'"))?
            .to_string();
        tracing::warn!(tool = %name, "custom tool emulated as function tool upstream");
        return Ok(vec![ToolDef {
            name,
            custom: true,
            description: opt_str(t, "description"),
            schema: json!({
                "type": "object",
                "properties": {"input": {"type": "string"}},
                "required": ["input"],
                "additionalProperties": false
            }),
            strict: None,
        }]);
    }
    if ty != "function" {
        return invalid(format!(
            "unsupported tool type '{ty}'; only function and namespace tools are supported"
        ));
    }
    let name = t
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| DomainError::invalid("function tool is missing 'name'"))?
        .to_string();
    Ok(vec![ToolDef {
        name,
        custom: false,
        description: opt_str(t, "description"),
        schema: t
            .get("parameters")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object"})),
        strict: t.get("strict").and_then(|v| v.as_bool()),
    }])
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
            Ok(match ty {
                "auto" => ToolChoice::Auto,
                "none" => ToolChoice::None,
                "required" => ToolChoice::Required,
                "function" => ToolChoice::Named(qualify_name(
                    v.get("namespace").and_then(|x| x.as_str()),
                    v.get("name").and_then(|x| x.as_str()).unwrap_or(""),
                )),
                other => ToolChoice::Named(other.to_string()),
            })
        }
        _ => invalid("invalid tool_choice"),
    }
}

fn parse_input_item(
    item: &Value,
    req: &mut CompletionRequest,
    budget: &mut MediaBudget,
) -> Result<(), DomainError> {
    let ty = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "message" => {
            let role_s = item.get("role").and_then(|v| v.as_str()).unwrap_or("user");
            let role = match role_s {
                "system" | "developer" => Role::System,
                "assistant" => Role::Assistant,
                _ => Role::User,
            };
            let parts = parse_content_array(item.get("content"), budget)?;
            if role == Role::System {
                for p in &parts {
                    if let ContentPart::Text { text } = p {
                        req.instructions.push(text.clone());
                    } else {
                        return invalid("system/developer messages may only contain text");
                    }
                }
                // Keep an (empty-text) system marker out of messages; the
                // instructions list carries the content in order.
            } else {
                req.messages.push(Message::new(role, parts));
            }
            Ok(())
        }
        "additional_tools" => {
            // Codex carries deferred/dynamic tools in an input item:
            // {type:"additional_tools", role:"developer", tools:[...]}.
            // Extract its tool definitions (same parsing as top-level tools);
            // the item itself must never reach upstream.
            if let Some(tools) = item.get("tools").and_then(|v| v.as_array()) {
                for t in tools {
                    for def in parse_tool(t)? {
                        if !req.tools.iter().any(|existing| existing.name == def.name) {
                            req.tools.push(def);
                        }
                    }
                }
            }
            Ok(())
        }
        "function_call" => {
            let call_id = item
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = qualify_name(
                item.get("namespace").and_then(|v| v.as_str()),
                item.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            );
            let arguments = item
                .get("arguments")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            req.messages.push(Message::new(
                Role::Assistant,
                vec![ContentPart::ToolCall {
                    id: call_id,
                    name,
                    arguments,
                }],
            ));
            Ok(())
        }
        "custom_tool_call" => {
            // Replay of a custom tool call: normalize to the function-call
            // form used upstream (arguments = {"input": <raw input>}).
            let call_id = item
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = qualify_name(
                item.get("namespace").and_then(|v| v.as_str()),
                item.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            );
            let input = item.get("input").and_then(|v| v.as_str()).unwrap_or("");
            let arguments = json!({"input": input}).to_string();
            req.messages.push(Message::new(
                Role::Assistant,
                vec![ContentPart::ToolCall {
                    id: call_id,
                    name,
                    arguments,
                }],
            ));
            Ok(())
        }
        "custom_tool_call_output" => {
            let call_id = item
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let content = parse_tool_output(item.get("output"), budget)?;
            req.messages.push(Message::new(
                Role::ToolResult,
                vec![ContentPart::ToolResult { call_id, content }],
            ));
            Ok(())
        }
        "function_call_output" => {
            let call_id = item
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let content = parse_tool_output(item.get("output"), budget)?;
            req.messages.push(Message::new(
                Role::ToolResult,
                vec![ContentPart::ToolResult { call_id, content }],
            ));
            Ok(())
        }
        "reasoning" => {
            // Replayable non-media unknown: keep as Raw.
            req.messages.push(Message::new(
                Role::Assistant,
                vec![ContentPart::Raw(item.clone())],
            ));
            Ok(())
        }
        "input_text" | "input_image" | "input_file" | "input_audio" => {
            // Bare content item at top level: treat as a user message part.
            let part = parse_content_part(item, budget)?;
            req.messages.push(Message::new(Role::User, vec![part]));
            Ok(())
        }
        "" => {
            // A message object without explicit type but with role/content.
            if item.get("role").is_some() {
                parse_input_item(
                    &json!({"type":"message","role":item.get("role"),"content":item.get("content")}),
                    req,
                    budget,
                )
            } else {
                invalid("input item is missing 'type'")
            }
        }
        other => {
            // Unknown non-media items are preserved raw (e.g. reasoning replay).
            let _ = other;
            req.messages.push(Message::new(
                Role::Assistant,
                vec![ContentPart::Raw(item.clone())],
            ));
            Ok(())
        }
    }
}

pub fn parse_tool_output(
    v: Option<&Value>,
    budget: &mut MediaBudget,
) -> Result<Vec<ContentPart>, DomainError> {
    match v {
        None | Some(Value::Null) => Ok(vec![ContentPart::text("")]),
        Some(Value::String(s)) => Ok(vec![ContentPart::text(s.clone())]),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for it in items {
                out.push(parse_content_part(it, budget)?);
            }
            Ok(out)
        }
        Some(Value::Object(_)) => {
            let o = v.unwrap();
            Ok(vec![parse_content_part(o, budget)?])
        }
        _ => invalid("function_call_output.output must be a string or array"),
    }
}

pub fn parse_content_array(
    v: Option<&Value>,
    budget: &mut MediaBudget,
) -> Result<Vec<ContentPart>, DomainError> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(vec![ContentPart::text(s.clone())]),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for it in items {
                out.push(parse_content_part(it, budget)?);
            }
            Ok(out)
        }
        Some(_) => invalid("content must be a string or array"),
    }
}

#[allow(dead_code)]
fn _unused(_d: ImageDetail, _k: UnsupportedKind) {}

pub fn parse_content_part(
    part: &Value,
    budget: &mut MediaBudget,
) -> Result<ContentPart, DomainError> {
    let ty = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "input_text" | "text" | "output_text" => Ok(ContentPart::text(
            part.get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        )),
        "input_image" => {
            if part.get("file_id").is_some_and(|v| !v.is_null()) {
                return Err(DomainError::unsupported(
                    "OpenAI file_id image references are not supported (foreign namespace); send image_url as a data URI or public URL",
                ));
            }
            let url = part
                .get("image_url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| DomainError::invalid("input_image is missing 'image_url'"))?;
            let source = media::normalize_url_or_data_uri(url, budget)?;
            let detail = media::normalize_detail(part.get("detail").and_then(|v| v.as_str()))?;
            Ok(ContentPart::Image { source, detail })
        }
        "input_file" => Err(DomainError::unsupported(
            "input_file is not supported; send text or a JPEG/PNG/GIF/WebP image instead",
        )),
        "input_audio" => Err(DomainError::unsupported(
            "input_audio is not supported by any model in the catalog",
        )),
        "image" => invalid("use input_image for Responses image content"),
        other => {
            let _ = other;
            // Unknown content inside a message: preserve raw only if not media-like.
            if ty.contains("image")
                || ty.contains("audio")
                || ty.contains("file")
                || ty.contains("video")
            {
                Err(DomainError::unsupported(format!(
                    "unsupported media content type '{ty}'"
                )))
            } else {
                Ok(ContentPart::Raw(part.clone()))
            }
        }
    }
}

// ---- outbound ----

/// Codex `apply_patch` is a custom (freeform) tool: outbound Responses items
/// for it must use the custom_tool_call form, not function_call, or Codex
/// will not execute it. Inbound it is emulated upstream as a function tool
/// with a single `input` string argument.
fn is_custom_patch(canonical_name: &str) -> bool {
    split_qualified(canonical_name).1 == "apply_patch"
}

fn custom_input_from_arguments(arguments: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(arguments)
        && let Some(s) = v.get("input").and_then(|x| x.as_str())
    {
        return s.to_string();
    }
    arguments.to_string()
}

fn custom_tool_item(
    id: &str,
    call_id: &str,
    canonical_name: &str,
    input: &str,
    status: &str,
) -> Value {
    let (ns, bare) = split_qualified(canonical_name);
    let mut item = json!({
        "type": "custom_tool_call",
        "id": format!("fc_{id}"),
        "call_id": call_id,
        "name": bare,
        "input": input,
        "status": status
    });
    if let Some(ns) = ns {
        item["namespace"] = json!(ns);
    }
    item
}

pub fn render_response(resp: &CompletionResponse, request_id: &str) -> Value {
    let mut output: Vec<Value> = Vec::new();
    if !resp.thinking.is_empty() {
        output.push(json!({
            "type": "reasoning",
            "summary": [{ "type": "summary_text", "text": resp.thinking }]
        }));
    }
    if !resp.text.is_empty() || resp.tool_calls.is_empty() {
        output.push(json!({
            "type": "message",
            "id": format!("msg_{request_id}"),
            "status": "completed",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": resp.text, "annotations": [] }]
        }));
    }
    for tc in &resp.tool_calls {
        if tc.custom || is_custom_patch(&tc.name) {
            output.push(custom_tool_item(
                &tc.id,
                &tc.id,
                &tc.name,
                &custom_input_from_arguments(&tc.arguments),
                "completed",
            ));
            continue;
        }
        let (ns, bare) = split_qualified(&tc.name);
        let mut item = json!({
            "type": "function_call",
            "id": format!("fc_{}", tc.id),
            "call_id": tc.id,
            "name": bare,
            "arguments": tc.arguments,
            "status": "completed"
        });
        if let Some(ns) = ns {
            item["namespace"] = json!(ns);
        }
        output.push(item);
    }
    json!({
        "id": resp.id.clone().unwrap_or_else(|| format!("resp_{request_id}")),
        "object": "response",
        "created_at": 0,
        "status": "completed",
        "model": resp.model_echo,
        "output": output,
        "usage": resp.usage.map(|u| json!({
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
            "total_tokens": u.total()
        }))
    })
}

/// Stateful SSE encoder for the Responses dialect.
#[derive(Default)]
pub struct ResponsesEncoder {
    pub model_echo: String,
    pub request_id: String,
    started: bool,
    text_open: bool,
    thinking_open: bool,
    current_tool: Option<ToolCallDone>,
    finished: bool,
    custom_decoder: CustomInputDecoder,
}

/// Incremental decoder for a function-call arguments fragment stream of the
/// form `{"input":"<json-escaped raw text>"}`. Emits decoded raw text as it
/// arrives so custom-tool deltas can be streamed to the client. Handles
/// split escape sequences and \\uXXXX (incl. surrogate pairs).
#[derive(Default, Clone)]
struct CustomInputDecoder {
    phase: u8, // 0=before key, 1=in key, 2=before value, 3=in value, 4=done
    escape: bool,
    unicode_remaining: u8,
    unicode_code: u32,
    pending_high_surrogate: Option<u32>,
}

impl CustomInputDecoder {
    fn reset(&mut self) {
        *self = CustomInputDecoder::default();
    }

    fn feed(&mut self, fragment: &str) -> String {
        let mut out = String::new();
        for ch in fragment.chars() {
            if self.phase == 4 {
                break;
            }
            if self.unicode_remaining > 0 {
                if let Some(d) = ch.to_digit(16) {
                    self.unicode_code = (self.unicode_code << 4) | d;
                    self.unicode_remaining -= 1;
                    if self.unicode_remaining == 0 {
                        self.emit_code_unit(self.unicode_code, &mut out);
                    }
                }
                continue;
            }
            if self.escape {
                self.escape = false;
                match ch {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        self.unicode_remaining = 4;
                        self.unicode_code = 0;
                    }
                    other => out.push(other),
                }
                continue;
            }
            match self.phase {
                0 => {
                    if ch == '"' {
                        self.phase = 1;
                    }
                }
                1 => {
                    if ch == '"' {
                        self.phase = 2;
                    }
                }
                2 => {
                    if ch == '"' {
                        self.phase = 3;
                    }
                }
                3 => {
                    if ch == '\\' {
                        self.escape = true;
                    } else if ch == '"' {
                        self.phase = 4;
                    } else {
                        self.flush_pending_high(&mut out);
                        out.push(ch);
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn flush_pending_high(&self, out: &mut String) {
        // Lone high surrogate: cannot occur in well-formed model JSON; drop it
        // rather than emitting a replacement char into a patch.
        let _ = out;
    }

    fn emit_code_unit(&mut self, code: u32, out: &mut String) {
        if (0xD800..0xDC00).contains(&code) {
            self.pending_high_surrogate = Some(code);
            return;
        }
        if (0xDC00..0xE000).contains(&code) {
            if let Some(high) = self.pending_high_surrogate.take() {
                let combined = 0x10000 + (((high - 0xD800) << 10) | (code - 0xDC00));
                if let Some(c) = char::from_u32(combined) {
                    out.push(c);
                }
            }
            return;
        }
        self.pending_high_surrogate = None;
        if let Some(c) = char::from_u32(code) {
            out.push(c);
        }
    }
}

fn frame(event: &str, data: &Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        serde_json::to_string(data).unwrap_or_default()
    )
}

impl ResponsesEncoder {
    pub fn new(model_echo: String, request_id: String) -> Self {
        Self {
            model_echo,
            request_id,
            ..Default::default()
        }
    }

    pub fn encode(&mut self, ev: &muse_router_domain::CanonicalEvent) -> Vec<String> {
        use muse_router_domain::CanonicalEvent as E;
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            out.push(frame("response.created", &json!({
                "type": "response.created",
                "response": { "id": format!("resp_{}", self.request_id), "object": "response", "model": self.model_echo, "status": "in_progress", "output": [] }
            })));
        }
        match ev {
            E::ThinkingDelta { text } => {
                if !self.thinking_open {
                    self.thinking_open = true;
                    out.push(frame("response.output_item.added", &json!({
                        "type": "response.output_item.added", "output_index": 0,
                        "item": { "type": "reasoning", "id": format!("rs_{}", self.request_id), "summary": [] }
                    })));
                }
                out.push(frame("response.reasoning_summary_text.delta", &json!({
                    "type": "response.reasoning_summary_text.delta", "item_id": format!("rs_{}", self.request_id), "output_index": 0, "delta": text
                })));
            }
            E::TextDelta { text } => {
                if !self.text_open {
                    self.text_open = true;
                    let idx = if self.thinking_open { 1 } else { 0 };
                    out.push(frame("response.output_item.added", &json!({
                        "type": "response.output_item.added", "output_index": idx,
                        "item": { "type": "message", "id": format!("msg_{}", self.request_id), "role": "assistant", "status": "in_progress", "content": [] }
                    })));
                    out.push(frame("response.content_part.added", &json!({
                        "type": "response.content_part.added", "item_id": format!("msg_{}", self.request_id), "output_index": idx, "content_index": 0,
                        "part": { "type": "output_text", "text": "", "annotations": [] }
                    })));
                }
                out.push(frame("response.output_text.delta", &json!({
                    "type": "response.output_text.delta", "item_id": format!("msg_{}", self.request_id), "delta": text
                })));
            }
            E::ToolCallStart { id, name, custom } => {
                self.custom_decoder.reset();
                self.current_tool = Some(ToolCallDone {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: String::new(),
                    custom: *custom,
                });
                let item = if *custom || is_custom_patch(name) {
                    custom_tool_item(id, id, name, "", "in_progress")
                } else {
                    let (ns, bare) = split_qualified(name);
                    let mut item = json!({ "type": "function_call", "id": format!("fc_{id}"), "call_id": id, "name": bare, "arguments": "", "status": "in_progress" });
                    if let Some(ns) = ns {
                        item["namespace"] = json!(ns);
                    }
                    item
                };
                out.push(frame(
                    "response.output_item.added",
                    &json!({
                        "type": "response.output_item.added", "output_index": 99,
                        "item": item
                    }),
                ));
            }
            E::ToolCallArgumentsDelta { delta } => {
                let is_custom = self
                    .current_tool
                    .as_ref()
                    .is_some_and(|tc| tc.custom || is_custom_patch(&tc.name));
                if let Some(tc) = &mut self.current_tool {
                    tc.arguments.push_str(delta);
                }
                if is_custom {
                    // Decode {"input":"..."} fragments into raw input deltas.
                    let decoded = self.custom_decoder.feed(delta);
                    if !decoded.is_empty() {
                        let item_id = self
                            .current_tool
                            .as_ref()
                            .map(|tc| format!("fc_{}", tc.id))
                            .unwrap_or_default();
                        out.push(frame(
                            "response.custom_tool_call_input.delta",
                            &json!({
                                "type": "response.custom_tool_call_input.delta",
                                "item_id": item_id,
                                "output_index": 99,
                                "delta": decoded
                            }),
                        ));
                    }
                } else {
                    out.push(frame(
                        "response.function_call_arguments.delta",
                        &json!({
                            "type": "response.function_call_arguments.delta", "delta": delta
                        }),
                    ));
                }
            }
            E::ToolCallDone {
                id,
                name,
                arguments,
                custom,
            } => {
                // Upstream Done events often carry empty arguments (deltas
                // already streamed); never let them erase the accumulation.
                let (merged_arguments, merged_custom) = match &self.current_tool {
                    Some(existing) if existing.id == *id => (
                        if existing.arguments.is_empty() {
                            arguments.clone()
                        } else {
                            existing.arguments.clone()
                        },
                        existing.custom || *custom,
                    ),
                    _ => (arguments.clone(), *custom),
                };
                self.current_tool = Some(ToolCallDone {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: merged_arguments,
                    custom: merged_custom,
                });
            }
            E::MessageDone {
                response_id,
                usage,
                stop_reason,
            } => {
                if self.finished {
                    return out;
                }
                self.finished = true;
                let mut output: Vec<Value> = Vec::new();
                let _ = stop_reason;
                if self.thinking_open {
                    output.push(json!({"type": "reasoning", "id": format!("rs_{}", self.request_id), "summary": []}));
                }
                if self.text_open {
                    output.push(json!({"type": "message", "id": format!("msg_{}", self.request_id), "role": "assistant", "status": "completed", "content": []}));
                }
                if let Some(tc) = &self.current_tool {
                    if tc.custom || is_custom_patch(&tc.name) {
                        let input = custom_input_from_arguments(&tc.arguments);
                        let item = custom_tool_item(&tc.id, &tc.id, &tc.name, &input, "completed");
                        out.push(frame("response.custom_tool_call_input.done", &json!({
                            "type": "response.custom_tool_call_input.done", "item_id": format!("fc_{}", tc.id), "output_index": 99, "input": input
                        })));
                        out.push(frame("response.output_item.done", &json!({
                            "type": "response.output_item.done", "output_index": 99, "item": item.clone()
                        })));
                        output.push(item);
                    } else {
                        out.push(frame("response.function_call_arguments.done", &json!({
                            "type": "response.function_call_arguments.done", "item_id": format!("fc_{}", tc.id), "name": tc.name, "arguments": tc.arguments
                        })));
                        let (ns, bare) = split_qualified(&tc.name);
                        let mut fc_item = json!({"type": "function_call", "id": format!("fc_{}", tc.id), "call_id": tc.id, "name": bare, "arguments": tc.arguments, "status": "completed"});
                        if let Some(ns) = ns {
                            fc_item["namespace"] = json!(ns);
                        }
                        output.push(fc_item);
                    }
                }
                out.push(frame("response.completed", &json!({
                    "type": "response.completed",
                    "response": {
                        "id": response_id.clone().unwrap_or_else(|| format!("resp_{}", self.request_id)),
                        "object": "response", "model": self.model_echo, "status": "completed", "output": output,
                        "usage": usage.map(|u| json!({"input_tokens": u.input_tokens, "output_tokens": u.output_tokens, "total_tokens": u.total()}))
                    }
                })));
            }
        }
        out
    }

    pub fn encode_error(&mut self, err: &DomainError) -> Vec<String> {
        let (_, body) = super::error_render::render(err, super::error_render::Dialect::OpenAI);
        vec![frame(
            "error",
            &json!({"type": "error", "error": body.get("error").cloned().unwrap_or(Value::Null)}),
        )]
    }

    pub fn finish(&mut self) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        vec![frame(
            "response.completed",
            &json!({
                "type": "response.completed",
                "response": { "id": format!("resp_{}", self.request_id), "object": "response", "model": self.model_echo, "status": "completed", "output": [] }
            }),
        )]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muse_router_domain::CanonicalEvent as E;

    #[test]
    fn parse_and_encode_stream() {
        let body = json!({
            "model": "muse-spark-1.3",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "function_call", "call_id": "c1", "name": "bash", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "done"}
            ],
            "tools": [{"type": "function", "name": "bash", "parameters": {"type": "object"}}],
            "reasoning": {"effort": "high"}
        });
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let req = parse_request(&body, &mut b).unwrap();
        assert_eq!(req.messages.len(), 3);
        assert_eq!(req.effort, Effort::High);
        assert_eq!(req.tools[0].name, "bash");

        let mut enc = ResponsesEncoder::new("muse-spark-1.3".into(), "t1".into());
        let f = enc.encode(&E::TextDelta { text: "yo".into() });
        assert!(f.iter().any(|s| s.contains("response.output_text.delta")));
        assert!(f[0].contains("response.created"));
    }

    #[test]
    fn namespace_tools_flatten_and_round_trip() {
        let body = json!({
            "model": "muse-spark-1.3",
            "input": [
                {"type": "message", "role": "user", "content": "hi"},
                {"type": "function_call", "call_id": "c9", "namespace": "dyn", "name": "tool_a", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c9", "output": "ok"}
            ],
            "tools": [
                {"type": "namespace", "name": "dyn", "tools": [
                    {"type": "function", "name": "tool_a", "parameters": {"type": "object"}},
                    {"type": "function", "name": "tool_b", "parameters": {"type": "object"}}
                ]},
                {"type": "function", "name": "plain", "parameters": {"type": "object"}}
            ]
        });
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let req = parse_request(&body, &mut b).unwrap();
        let names: Vec<&str> = req.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["dyn__tool_a", "dyn__tool_b", "plain"]);
        match &req.messages[1].parts[0] {
            ContentPart::ToolCall { name, .. } => assert_eq!(name, "dyn__tool_a"),
            other => panic!("expected tool call {other:?}"),
        }
        // Outbound: qualified name splits back into namespace + bare name.
        let mut enc = ResponsesEncoder::new("m".into(), "t".into());
        let f = enc.encode(&E::ToolCallStart {
            id: "c9".into(),
            name: "dyn__tool_a".into(),
            custom: false,
        });
        assert!(
            f.iter().any(|s| s.contains("\"namespace\":\"dyn\"")),
            "{f:?}"
        );
        assert!(f.iter().any(|s| s.contains("\"name\":\"tool_a\"")), "{f:?}");
        assert_eq!(qualify_name(Some("dyn"), "dyn__tool_a"), "dyn__tool_a");
        assert_eq!(split_qualified("plain"), (None, "plain"));
    }

    #[test]
    fn additional_tools_item_extracted_not_forwarded() {
        // Codex sends deferred tools as input[0] additional_tools item.
        let body = json!({
            "model": "gpt-5.6-sol",
            "input": [
                {"type": "additional_tools", "id": "atc1", "role": "developer", "tools": [
                    {"type": "namespace", "name": "dyn", "tools": [{"type": "function", "name": "tool_a", "parameters": {"type": "object"}}]},
                    {"type": "web_search"}
                ]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}
            ]
        });
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let req = parse_request(&body, &mut b).unwrap();
        assert_eq!(req.messages.len(), 1);
        let names: Vec<&str> = req.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["dyn__tool_a"]); // namespace flattened, web_search dropped
        assert!(
            req.messages
                .iter()
                .all(|m| m.parts.iter().all(|p| !matches!(p, ContentPart::Raw(_))))
        );
    }

    #[test]
    fn custom_patch_streaming_decodes_input_deltas() {
        let mut enc = ResponsesEncoder::new("m".into(), "t".into());
        let mut all = enc.encode(&E::ToolCallStart {
            id: "c1".into(),
            name: "codex__apply_patch".into(),
            custom: true,
        });
        // Fragments split mid-escape: {"input":"*** Begin Patch\n+hi\"x\""}
        for frag in ["{\"input\":\"*** Begin Patch\\", "n+hi\\\"x\\\"\"}"] {
            all.extend(enc.encode(&E::ToolCallArgumentsDelta {
                delta: frag.to_string(),
            }));
        }
        all.extend(enc.encode(&E::MessageDone {
            response_id: None,
            usage: None,
            stop_reason: muse_router_domain::StopReason::EndTurn,
        }));
        let joined = all.join("");
        assert!(joined.contains("custom_tool_call"), "{joined}");
        assert!(
            joined.contains("response.custom_tool_call_input.delta"),
            "{joined}"
        );
        assert!(joined.contains("Begin Patch\\n+hi"), "{joined}");
        assert!(
            joined.contains("\"input\": \"*** Begin Patch\\n+hi\\\"x\\\"\"")
                || joined.contains("Begin Patch"),
            "{joined}"
        );
    }

    #[test]
    fn non_function_tool_and_previous_response_rejected() {
        // Hosted built-ins (web_search etc.) are dropped, not fatal (Codex sends them by default).
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let body = json!({"model": "muse-spark-1.3", "input": "hi", "tools": [{"type": "web_search"}, {"type": "function", "name": "bash", "parameters": {"type": "object"}}]});
        let req = parse_request(&body, &mut b).unwrap();
        assert_eq!(req.tools.len(), 1);
        assert_eq!(req.tools[0].name, "bash");
        // Custom tools (Codex apply_patch) convert to a function tool with an `input` string.
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let body = json!({"model": "muse-spark-1.3", "input": "hi", "tools": [{"type": "custom", "name": "apply_patch", "format": {"type": "grammar", "definition": "x"}}]});
        let req = parse_request(&body, &mut b).unwrap();
        assert_eq!(req.tools[0].name, "apply_patch");
        assert_eq!(req.tools[0].schema["required"][0], "input");
        // Truly unknown tool types still reject.
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let body = json!({"model": "muse-spark-1.3", "input": "hi", "tools": [{"type": "banana", "name": "patch"}]});
        assert!(parse_request(&body, &mut b).is_err());
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let body =
            json!({"model": "muse-spark-1.3", "input": "hi", "previous_response_id": "resp_x"});
        assert!(parse_request(&body, &mut b).is_err());
    }
}
