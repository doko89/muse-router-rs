//! Canonical (already application-prepared) request -> upstream Responses JSON.
use muse_router_domain::{CompletionRequest, ContentPart, ImageDetail, ImageSource, Role};
use serde_json::{Value, json};

fn image_url(source: &ImageSource, detail: ImageDetail) -> Value {
    let url = match source {
        ImageSource::DataUrl {
            media_type,
            data_base64,
        } => {
            format!("data:{media_type};base64,{data_base64}")
        }
        ImageSource::Url { url } => url.clone(),
    };
    // Upstream has no advertised `original` support; application already
    // clamps, this is a belt-and-braces clamp at the wire boundary.
    let d = detail.clamped_for_upstream();
    json!({"type": "input_image", "image_url": url, "detail": d.as_str()})
}

fn user_content(parts: &[ContentPart]) -> Vec<Value> {
    let mut out = Vec::new();
    for p in parts {
        match p {
            ContentPart::Text { text } => out.push(json!({"type": "input_text", "text": text})),
            ContentPart::Image { source, detail } => out.push(image_url(source, *detail)),
            ContentPart::ToolResult { .. }
            | ContentPart::ToolCall { .. }
            | ContentPart::Thinking { .. } => {}
            ContentPart::Raw(v) => out.push(v.clone()),
            ContentPart::UnsupportedMedia { .. } => {}
        }
    }
    out
}

fn tool_result_output(parts: &[ContentPart]) -> Value {
    let has_image = parts.iter().any(|p| matches!(p, ContentPart::Image { .. }));
    if !has_image {
        let text: String = parts
            .iter()
            .filter_map(|p| {
                if let ContentPart::Text { text } = p {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("");
        return Value::String(text);
    }
    let mut out = Vec::new();
    for p in parts {
        match p {
            ContentPart::Text { text } => out.push(json!({"type": "input_text", "text": text})),
            ContentPart::Image { source, detail } => out.push(image_url(source, *detail)),
            _ => {}
        }
    }
    Value::Array(out)
}

pub fn build(req: &CompletionRequest) -> Value {
    let mut input: Vec<Value> = Vec::new();
    for msg in &req.messages {
        match msg.role {
            Role::User => {
                // Anthropic carries tool_result blocks inside user messages;
                // emit those as function_call_output items, flushing any
                // surrounding user content in order.
                let mut pending: Vec<ContentPart> = Vec::new();
                for p in &msg.parts {
                    if let ContentPart::ToolResult { call_id, content } = p {
                        if !pending.is_empty() {
                            input.push(json!({"role": "user", "content": user_content(&pending)}));
                            pending.clear();
                        }
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": tool_result_output(content)
                        }));
                    } else {
                        pending.push(p.clone());
                    }
                }
                if !pending.is_empty() {
                    input.push(json!({"role": "user", "content": user_content(&pending)}));
                }
            }
            Role::Assistant => {
                let mut msg_parts: Vec<Value> = Vec::new();
                for p in &msg.parts {
                    match p {
                        ContentPart::Text { text } => {
                            msg_parts.push(json!({"type": "output_text", "text": text}))
                        }
                        ContentPart::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            // Flush any accumulated text message first.
                            if !msg_parts.is_empty() {
                                input.push(json!({"role": "assistant", "content": std::mem::take(&mut msg_parts)}));
                            }
                            input.push(json!({
                                "type": "function_call", "call_id": id, "name": name, "arguments": arguments
                            }));
                        }
                        ContentPart::Thinking { text, .. } if text.is_empty() => {}
                        ContentPart::Thinking { text, .. } => {
                            if !msg_parts.is_empty() {
                                input.push(json!({"role": "assistant", "content": std::mem::take(&mut msg_parts)}));
                            }
                            input.push(json!({
                                "type": "reasoning",
                                "summary": [{ "type": "summary_text", "text": text }]
                            }));
                        }
                        ContentPart::Raw(v) => {
                            if !msg_parts.is_empty() {
                                input.push(json!({"role": "assistant", "content": std::mem::take(&mut msg_parts)}));
                            }
                            input.push(v.clone());
                        }
                        ContentPart::Image { .. }
                        | ContentPart::UnsupportedMedia { .. }
                        | ContentPart::ToolResult { .. } => {}
                    }
                }
                if !msg_parts.is_empty() {
                    input.push(json!({"role": "assistant", "content": msg_parts}));
                }
            }
            Role::ToolResult => {
                for p in &msg.parts {
                    match p {
                        ContentPart::ToolResult { call_id, content } => {
                            input.push(json!({
                                "type": "function_call_output",
                                "call_id": call_id,
                                "output": tool_result_output(content)
                            }));
                        }
                        ContentPart::Text { .. } | ContentPart::Image { .. } => {
                            // Bare media/text on a tool-result-role message
                            // (Chat tool messages are normalized to ToolResult
                            // parts by the inbound converter; this is a guard).
                            input
                                .push(json!({"role": "user", "content": user_content(&msg.parts)}));
                            break;
                        }
                        _ => {}
                    }
                }
            }
            Role::System => {
                // System content lives in `instructions`; keep order-safe text here too.
                let content = user_content(&msg.parts);
                if !content.is_empty() {
                    input.push(json!({"role": "system", "content": content}));
                }
            }
        }
    }

    // Debug aid: item kinds and call_ids only (no content), to diagnose
    // tool-call/tool-result pairing against upstream validation.
    let debug_items: Vec<String> = input
        .iter()
        .map(|i| {
            let ty = i
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or(i.get("role").and_then(|v| v.as_str()).unwrap_or("?"));
            let call = i.get("call_id").and_then(|v| v.as_str()).unwrap_or("");
            if call.is_empty() {
                ty.to_string()
            } else {
                format!("{ty}:{call}")
            }
        })
        .collect();
    tracing::debug!(items = ?debug_items, "upstream payload input");

    let mut payload = json!({
        "model": req.model,
        "input": input,
        "stream": true,
    });
    if !req.instructions.is_empty() {
        payload["instructions"] = json!(req.instructions.join("\n\n"));
    }
    if !req.tools.is_empty() {
        payload["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|t| {
                    let mut tool = json!({
                        "type": "function",
                        "name": t.name,
                        "parameters": t.schema,
                    });
                    if let Some(d) = &t.description {
                        tool["description"] = json!(d);
                    }
                    if let Some(s) = t.strict {
                        tool["strict"] = json!(s);
                    }
                    tool
                })
                .collect(),
        );
    }
    // No tool_choice field upstream (only "auto" is accepted; omitting == auto).
    // tool_choice=none was emulated in application by sending no tools.
    if let Some(effort) = req.effort.as_str() {
        let mut reasoning = json!({"effort": effort});
        if let Some(summary) = &req.reasoning_summary {
            reasoning["summary"] = json!(summary);
        }
        payload["reasoning"] = reasoning;
    }
    if let Some(max) = req.max_output_tokens {
        payload["max_output_tokens"] = json!(max);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;
    use muse_router_domain::{ImageSource, Message, ToolDef};

    #[test]
    fn payload_shapes() {
        let mut req = CompletionRequest::new("muse-spark-1.3");
        req.instructions = vec!["sys".into()];
        req.tools = vec![ToolDef {
            name: "_bash".into(),
            custom: false,
            description: None,
            schema: json!({"type": "object"}),
            strict: None,
        }];
        req.messages = vec![
            Message::new(
                Role::User,
                vec![
                    ContentPart::text("look"),
                    ContentPart::Image {
                        source: ImageSource::Url {
                            url: "https://x/y.png".into(),
                        },
                        detail: ImageDetail::Original,
                    },
                ],
            ),
            Message::new(
                Role::Assistant,
                vec![ContentPart::ToolCall {
                    id: "c1".into(),
                    name: "_bash".into(),
                    arguments: "{}".into(),
                }],
            ),
            Message::new(
                Role::ToolResult,
                vec![ContentPart::ToolResult {
                    call_id: "c1".into(),
                    content: vec![ContentPart::text("ok")],
                }],
            ),
            // Anthropic style: tool_result block inside a user message
            Message::new(
                Role::User,
                vec![ContentPart::ToolResult {
                    call_id: "c2".into(),
                    content: vec![ContentPart::text("done")],
                }],
            ),
        ];
        let p = build(&req);
        assert_eq!(p["instructions"], "sys");
        assert_eq!(p["tools"][0]["name"], "_bash");
        assert!(p.get("tool_choice").is_none());
        let input = p["input"].as_array().unwrap();
        assert_eq!(input[0]["content"][1]["type"], "input_image");
        assert_eq!(input[0]["content"][1]["detail"], "auto"); // original clamped
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(input[2]["type"], "function_call_output");
        assert_eq!(input[2]["output"], "ok");
        // tool_result inside a user message also becomes function_call_output
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["call_id"], "c2");
        assert_eq!(input[3]["output"], "done");
    }
}
