pub mod error;
pub mod model;
pub mod ports;
pub mod request;
pub mod stream;

pub use error::DomainError;
pub use model::{Effort, ModelId, StopReason, Usage};
pub use ports::{CredentialProvider, ModelProvider};
pub use request::{
    CompletionRequest, ContentPart, ImageDetail, ImageSource, Message, Role, ToolChoice, ToolDef,
    UnsupportedKind, UnsupportedMedia,
};
pub use stream::{CanonicalEvent, CompletionResponse, ToolCallDone, aggregate};
