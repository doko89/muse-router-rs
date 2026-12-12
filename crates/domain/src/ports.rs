use crate::error::DomainError;
use crate::request::CompletionRequest;
use crate::stream::CanonicalEvent;
use futures_util::stream::BoxStream;
use secrecy::SecretString;
use std::future::Future;
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Upstream model provider port. Implementations receive a *prepared*
/// request: resolved model, upstream (prefixed) tool names, clamped
/// effort, media policy applied. They always stream.
pub trait ModelProvider: Send + Sync {
    fn stream<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<BoxStream<'static, Result<CanonicalEvent, DomainError>>, DomainError>>;
}

/// Credential port: yields the subscription apiKey (minting once if needed).
pub trait CredentialProvider: Send + Sync {
    fn api_key<'a>(&'a self) -> BoxFuture<'a, Result<SecretString, DomainError>>;
    fn is_ready(&self) -> bool;
}
