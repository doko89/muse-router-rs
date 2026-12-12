use crate::model::Effort;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageSource {
    DataUrl {
        media_type: String,
        data_base64: String,
    },
    Url {
        url: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ImageDetail {
    #[default]
    Auto,
    Low,
    High,
    Original,
}

impl ImageDetail {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "auto" => ImageDetail::Auto,
            "low" => ImageDetail::Low,
            "high" => ImageDetail::High,
            "original" => ImageDetail::Original,
            _ => return None,
        })
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            ImageDetail::Auto => "auto",
            ImageDetail::Low => "low",
            ImageDetail::High => "high",
            ImageDetail::Original => "original",
        }
    }
    /// Upstream does not advertise `original`; degrade to Auto (application media policy).
    pub fn clamped_for_upstream(&self) -> ImageDetail {
        if *self == ImageDetail::Original {
            ImageDetail::Auto
        } else {
            *self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedKind {
    File,
    Audio,
    Video,
    Document,
    OtherImageFormat,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnsupportedMedia {
    pub kind: UnsupportedKind,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    Image {
        source: ImageSource,
        #[serde(default)]
        detail: ImageDetail,
    },
    UnsupportedMedia {
        kind: UnsupportedKind,
        detail: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    ToolResult {
        call_id: String,
        content: Vec<ContentPart>,
    },
    Thinking {
        text: String,
        #[serde(default)]
        signature: Option<String>,
    },
    Raw(Value),
}

impl ContentPart {
    pub fn text(s: impl Into<String>) -> Self {
        ContentPart::Text { text: s.into() }
    }
    pub fn has_image(&self) -> bool {
        match self {
            ContentPart::Image { .. } => true,
            ContentPart::ToolResult { content, .. } => content.iter().any(|p| p.has_image()),
            _ => false,
        }
    }
    pub fn has_unsupported(&self) -> bool {
        match self {
            ContentPart::UnsupportedMedia { .. } => true,
            ContentPart::ToolResult { content, .. } => content.iter().any(|p| p.has_unsupported()),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    System,
    ToolResult,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<ContentPart>,
}

impl Message {
    pub fn new(role: Role, parts: Vec<ContentPart>) -> Self {
        Self { role, parts }
    }
    pub fn user_text(s: impl Into<String>) -> Self {
        Self::new(Role::User, vec![ContentPart::text(s)])
    }
    pub fn can_carry_media(&self) -> bool {
        matches!(self.role, Role::User | Role::ToolResult)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    /// True when the client declared this as a freeform custom tool
    /// (emulated upstream as a function tool; Responses dialect only).
    #[serde(default)]
    pub custom: bool,
    #[serde(default)]
    pub description: Option<String>,
    pub schema: Value,
    #[serde(default)]
    pub strict: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    #[default]
    Auto,
    None,
    Required,
    Named(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletionRequest {
    /// Name exactly as sent by the client; echoed back in responses.
    pub client_model: String,
    /// Resolved upstream model (filled by application; inbound sets = client_model).
    pub model: String,
    #[serde(default)]
    pub instructions: Vec<String>,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub tools: Vec<ToolDef>,
    #[serde(default)]
    pub tool_choice: ToolChoice,
    #[serde(default)]
    pub effort: Effort,
    #[serde(default)]
    pub reasoning_summary: Option<String>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub parallel_tool_calls: Option<bool>,
}

impl CompletionRequest {
    pub fn new(client_model: impl Into<String>) -> Self {
        let m = client_model.into();
        Self {
            client_model: m.clone(),
            model: m,
            instructions: Vec::new(),
            messages: Vec::new(),
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            effort: Effort::Off,
            reasoning_summary: None,
            max_output_tokens: None,
            stream: false,
            parallel_tool_calls: None,
        }
    }
}
