use crate::model::{StopReason, Usage};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallDone {
    pub id: String,
    pub name: String,
    pub arguments: String,
    #[serde(default)]
    pub custom: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CanonicalEvent {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ToolCallStart {
        id: String,
        name: String,
        #[serde(default)]
        custom: bool,
    },
    ToolCallArgumentsDelta {
        delta: String,
    },
    ToolCallDone {
        id: String,
        name: String,
        arguments: String,
        #[serde(default)]
        custom: bool,
    },
    MessageDone {
        response_id: Option<String>,
        usage: Option<Usage>,
        stop_reason: StopReason,
    },
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CompletionResponse {
    pub id: Option<String>,
    pub model_echo: String,
    pub text: String,
    pub thinking: String,
    pub tool_calls: Vec<ToolCallDone>,
    pub usage: Option<Usage>,
    pub stop_reason: StopReason,
}

/// Aggregate a canonical event stream into a single response.
/// Tool-call arguments arriving as deltas are concatenated per call id
/// (falls back to the final `arguments` from ToolCallDone when present).
pub fn aggregate(model_echo: &str, events: Vec<CanonicalEvent>) -> CompletionResponse {
    let mut out = CompletionResponse {
        model_echo: model_echo.to_string(),
        ..Default::default()
    };
    let mut current_tool: Option<usize> = None;
    for ev in events {
        match ev {
            CanonicalEvent::TextDelta { text } => out.text.push_str(&text),
            CanonicalEvent::ThinkingDelta { text } => out.thinking.push_str(&text),
            CanonicalEvent::ToolCallStart { id, name, custom } => {
                out.tool_calls.push(ToolCallDone {
                    id,
                    name,
                    arguments: String::new(),
                    custom,
                });
                current_tool = Some(out.tool_calls.len() - 1);
                out.stop_reason = StopReason::ToolUse;
            }
            CanonicalEvent::ToolCallArgumentsDelta { delta } => {
                if let Some(i) = current_tool
                    && let Some(tc) = out.tool_calls.get_mut(i)
                {
                    tc.arguments.push_str(&delta);
                }
            }
            CanonicalEvent::ToolCallDone {
                id,
                name,
                arguments,
                custom,
            } => {
                let existing = out.tool_calls.iter_mut().find(|t| t.id == id);
                match existing {
                    Some(tc) => {
                        if tc.arguments.is_empty() && !arguments.is_empty() {
                            tc.arguments = arguments;
                        }
                        tc.custom = tc.custom || custom;
                    }
                    None => out.tool_calls.push(ToolCallDone {
                        id,
                        name,
                        arguments,
                        custom,
                    }),
                }
                out.stop_reason = StopReason::ToolUse;
            }
            CanonicalEvent::MessageDone {
                response_id,
                usage,
                stop_reason,
            } => {
                out.id = response_id;
                out.usage = usage;
                // ToolUse inferred from presence of calls wins over EndTurn.
                if stop_reason == StopReason::ToolUse || !out.tool_calls.is_empty() {
                    // if upstream said tool_use but we have no calls recorded (streaming
                    // path where Done events were not collected), still honour it.
                    if !out.tool_calls.is_empty() || stop_reason == StopReason::ToolUse {
                        out.stop_reason = StopReason::ToolUse;
                    }
                } else {
                    out.stop_reason = stop_reason;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_concatenates_deltas() {
        let evs = vec![
            CanonicalEvent::TextDelta { text: "he".into() },
            CanonicalEvent::TextDelta { text: "llo".into() },
            CanonicalEvent::ToolCallStart {
                id: "c1".into(),
                name: "x".into(),
                custom: false,
            },
            CanonicalEvent::ToolCallArgumentsDelta {
                delta: "{\"a\"".into(),
            },
            CanonicalEvent::ToolCallArgumentsDelta {
                delta: ":1}".into(),
            },
            CanonicalEvent::MessageDone {
                response_id: Some("r1".into()),
                usage: None,
                stop_reason: StopReason::ToolUse,
            },
        ];
        let r = aggregate("m", evs);
        assert_eq!(r.text, "hello");
        assert_eq!(r.tool_calls[0].arguments, "{\"a\":1}");
        assert_eq!(r.stop_reason, StopReason::ToolUse);
    }
}
