use std::sync::Arc;

use futures_util::{StreamExt, TryStreamExt};
use muse_router_domain::{
    CanonicalEvent, CompletionRequest, CompletionResponse, DomainError, Effort, ModelProvider,
    ToolChoice, aggregate,
};

use crate::media_policy;
use crate::model_alias;
use crate::settings::RouterSettings;
use crate::tool_names::ToolNameMap;

/// Use case: resolve model alias, apply tool/effort/media policy, call the
/// upstream provider with prepared (upstream-named) tools, and restore
/// original tool names on every event.
pub struct RouteCompletion {
    provider: Arc<dyn ModelProvider>,
    settings: RouterSettings,
}

impl RouteCompletion {
    pub fn new(provider: Arc<dyn ModelProvider>, settings: RouterSettings) -> Self {
        Self { provider, settings }
    }

    pub fn settings(&self) -> &RouterSettings {
        &self.settings
    }

    /// Prepare a request for upstream: resolves model, clamps effort and
    /// max_output_tokens, applies media policy, rewrites tool names,
    /// and handles tool_choice semantics. Returns (prepared, name_map).
    pub fn prepare(
        &self,
        mut req: CompletionRequest,
    ) -> Result<(CompletionRequest, ToolNameMap), DomainError> {
        let mut resolved = model_alias::resolve(&req.client_model, &self.settings)?;
        req.model = resolved.upstream.clone();

        // Vision fallback: a text-only model (e.g. ember) whose latest turn
        // carries an image is rerouted to a vision model instead of being
        // rejected. The client model echo is unchanged. Historical images
        // alone do not reroute (they become placeholders in media_policy).
        if !resolved.vision && media_policy::latest_turn_has_image(&req) {
            let fallback = crate::model_catalog::lookup(&self.settings.default_model)
                .filter(|info| info.vision)
                .map(|info| info.id.to_string())
                .unwrap_or_else(|| "muse-spark-1.3-contributor".to_string());
            if let Some(info) = crate::model_catalog::lookup(&fallback) {
                tracing::info!(
                    from = %resolved.upstream,
                    to = %fallback,
                    "text-only model with latest-turn image rerouted to vision model"
                );
                resolved.upstream = fallback.clone();
                resolved.vision = info.vision;
                resolved.max_output_tokens = info.max_output_tokens;
                resolved.max_effort = info.max_effort;
                req.model = fallback;
            }
        }

        // Effort clamp (never send unsupported levels upstream).
        let clamped = req.effort.clamp_max(resolved.max_effort);
        if clamped != req.effort && req.effort != Effort::Off {
            tracing::info!(model = %resolved.upstream, requested = ?req.effort, applied = ?clamped, "effort clamped for model");
        }
        req.effort = clamped;

        if let (Some(want), Some(max)) = (req.max_output_tokens, resolved.max_output_tokens)
            && want > max
        {
            req.max_output_tokens = Some(max);
        }

        if req.parallel_tool_calls == Some(false) {
            tracing::info!(model = %resolved.upstream, "parallel_tool_calls=false accepted but not forwarded upstream");
        }

        // Unsupported media / forbidden positions are enforced here too.
        media_policy::apply(&mut req, resolved.vision)?;

        // Tool-name map + tool_choice semantics.
        let map = ToolNameMap::build_from_defs(&req.tools)?;

        match req.tool_choice {
            ToolChoice::None => {
                // Emulate `none`: send no tools upstream at all.
                req.tools.clear();
            }
            ToolChoice::Required | ToolChoice::Named(_) => {
                // Upstream only accepts "auto" (omitted); degrade + warn.
                tracing::warn!(model = %resolved.upstream, tool_choice = ?req.tool_choice, "tool_choice required/named degraded to auto upstream");
                req.tool_choice = ToolChoice::Auto;
            }
            ToolChoice::Auto => {}
        }

        for t in req.tools.iter_mut() {
            t.name = map.to_upstream(&t.name);
        }
        // Tool calls replayed in history also carry upstream names.
        for m in req.messages.iter_mut() {
            for p in m.parts.iter_mut() {
                if let muse_router_domain::ContentPart::ToolCall { name, .. } = p {
                    *name = map.to_upstream(name);
                }
            }
        }
        Ok((req, map))
    }

    /// Streaming path: prepare, call provider, restore tool names per event.
    pub async fn execute(
        &self,
        req: CompletionRequest,
    ) -> Result<
        futures_util::stream::BoxStream<'static, Result<CanonicalEvent, DomainError>>,
        DomainError,
    > {
        let echo = req.client_model.clone();
        let (prepared, map) = self.prepare(req)?;
        let upstream_model = prepared.model.clone();
        let stream = self.provider.stream(&prepared).await?;
        let mapped = stream.map(move |item| {
            item.map(|ev| restore_names(ev, &map)).inspect_err(|_e| {
                let _ = &echo;
                let _ = &upstream_model;
            })
        });
        Ok(Box::pin(mapped))
    }

    /// Non-streaming path: collect the canonical stream into one response.
    pub async fn collect(&self, req: CompletionRequest) -> Result<CompletionResponse, DomainError> {
        let echo = req.client_model.clone();
        let mut stream = self.execute(req).await?;
        let mut events = Vec::new();
        let mut saw_done = false;
        while let Some(item) = stream.next().await {
            match item {
                Ok(ev) => {
                    if matches!(ev, CanonicalEvent::MessageDone { .. }) {
                        saw_done = true;
                    }
                    events.push(ev);
                }
                Err(e) => return Err(e),
            }
        }
        if !saw_done {
            return Err(DomainError::UpstreamUnavailable(
                "upstream stream ended without completion".into(),
            ));
        }
        Ok(aggregate(&echo, events))
    }
}

/// Restore original tool names on tool-call events via the per-request map.
fn restore_names(ev: CanonicalEvent, map: &ToolNameMap) -> CanonicalEvent {
    match ev {
        CanonicalEvent::ToolCallStart { id, name, .. } => {
            let original = map.to_original(&name);
            let custom = map.is_custom(&original);
            CanonicalEvent::ToolCallStart {
                id,
                name: original,
                custom,
            }
        }
        CanonicalEvent::ToolCallDone {
            id,
            name,
            arguments,
            ..
        } => {
            let original = map.to_original(&name);
            let custom = map.is_custom(&original);
            CanonicalEvent::ToolCallDone {
                id,
                name: original,
                arguments,
                custom,
            }
        }
        other => other,
    }
}

/// Re-export helper used by tests / adapters to drive `collect` over a
/// manually supplied event stream without a provider.
pub async fn collect_from_stream<S>(
    model_echo: &str,
    stream: S,
) -> Result<CompletionResponse, DomainError>
where
    S: futures_util::Stream<Item = Result<CanonicalEvent, DomainError>> + Unpin,
{
    let events: Vec<CanonicalEvent> = stream.try_collect().await?;
    Ok(aggregate(model_echo, events))
}

#[cfg(test)]
mod tests {
    use super::*;
    use muse_router_domain::{ContentPart, Message, Role};

    #[test]
    fn tool_choice_none_clears_tools() {
        struct Never;
        impl ModelProvider for Never {
            fn stream<'a>(
                &'a self,
                _req: &'a CompletionRequest,
            ) -> muse_router_domain::ports::BoxFuture<
                'a,
                Result<
                    futures_util::stream::BoxStream<'static, Result<CanonicalEvent, DomainError>>,
                    DomainError,
                >,
            > {
                Box::pin(async move {
                    let boxed: futures_util::stream::BoxStream<
                        'static,
                        Result<CanonicalEvent, DomainError>,
                    > = Box::pin(futures_util::stream::empty());
                    Ok(boxed)
                })
            }
        }
        let uc = RouteCompletion::new(Arc::new(Never), RouterSettings::default());
        let mut req = CompletionRequest::new("muse-spark-1.3");
        req.tool_choice = ToolChoice::None;
        req.tools = vec![muse_router_domain::ToolDef {
            name: "bash".into(),
            custom: false,
            description: None,
            schema: serde_json::json!({"type": "object"}),
            strict: None,
        }];
        req.messages = vec![Message::user_text("hi")];
        let (prepared, _) = uc.prepare(req).unwrap();
        assert!(prepared.tools.is_empty());
        let _ = ContentPart::text("x");
        let _ = Role::User;
    }

    #[test]
    fn ember_with_latest_image_reroutes_to_spark_historical_stays() {
        struct Never;
        impl ModelProvider for Never {
            fn stream<'a>(
                &'a self,
                _req: &'a CompletionRequest,
            ) -> muse_router_domain::ports::BoxFuture<
                'a,
                Result<
                    futures_util::stream::BoxStream<'static, Result<CanonicalEvent, DomainError>>,
                    DomainError,
                >,
            > {
                Box::pin(async move {
                    let boxed: futures_util::stream::BoxStream<
                        'static,
                        Result<CanonicalEvent, DomainError>,
                    > = Box::pin(futures_util::stream::empty());
                    Ok(boxed)
                })
            }
        }
        use muse_router_domain::{ImageDetail, ImageSource};
        let uc = RouteCompletion::new(Arc::new(Never), RouterSettings::default());
        let img = || ContentPart::Image {
            source: ImageSource::Url {
                url: "https://x/y.png".into(),
            },
            detail: ImageDetail::Auto,
        };

        // Latest-turn image on ember -> rerouted to spark contributor, image kept.
        let mut req = CompletionRequest::new("muse-ember-1.1");
        req.messages = vec![Message::new(
            Role::User,
            vec![ContentPart::text("look"), img()],
        )];
        let (prepared, _) = uc.prepare(req).unwrap();
        assert_eq!(prepared.model, "muse-spark-1.3-contributor");
        assert_eq!(prepared.client_model, "muse-ember-1.1");
        assert!(matches!(
            prepared.messages[0].parts[1],
            ContentPart::Image { .. }
        ));

        // Historical image only -> stays ember, image becomes placeholder.
        let mut req = CompletionRequest::new("muse-ember-1.1");
        req.messages = vec![
            Message::new(Role::User, vec![img()]),
            Message::new(Role::Assistant, vec![ContentPart::text("nice")]),
            Message::user_text("thanks"),
        ];
        let (prepared, _) = uc.prepare(req).unwrap();
        assert_eq!(prepared.model, "muse-ember-1.1");
        assert_eq!(
            prepared.messages[0].parts[0],
            ContentPart::text("[image omitted: model does not support vision]")
        );

        // Plain text on ember -> stays ember.
        let mut req = CompletionRequest::new("muse-ember-1.1");
        req.messages = vec![Message::user_text("hi")];
        let (prepared, _) = uc.prepare(req).unwrap();
        assert_eq!(prepared.model, "muse-ember-1.1");
    }
}
