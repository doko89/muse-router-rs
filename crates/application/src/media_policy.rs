use muse_router_domain::{CompletionRequest, ContentPart, DomainError, ImageDetail, Role};

pub const IMAGE_OMITTED_PLACEHOLDER: &str = "[image omitted: model does not support vision]";

fn part_has_image(p: &ContentPart) -> bool {
    p.has_image()
}

fn msg_has_image(m: &muse_router_domain::Message) -> bool {
    m.parts.iter().any(part_has_image)
}

/// Indices of the "latest turn" for media-position policy:
/// the trailing contiguous batch of ToolResult messages if the request
/// ends with them, otherwise the last media-carrying-capable message.
fn latest_media_indices(req: &CompletionRequest) -> Vec<usize> {
    let n = req.messages.len();
    if n == 0 {
        return Vec::new();
    }
    // Trailing tool-result batch at the very end of the request.
    let mut trailing: Vec<usize> = Vec::new();
    let mut i = n;
    while i > 0 {
        let idx = i - 1;
        if req.messages[idx].role == Role::ToolResult {
            trailing.push(idx);
            i -= 1;
        } else {
            break;
        }
    }
    if !trailing.is_empty() {
        return trailing;
    }
    // Last message that can carry media (user).
    for idx in (0..n).rev() {
        if req.messages[idx].can_carry_media() {
            return vec![idx];
        }
    }
    Vec::new()
}

fn replace_images_with_placeholder(parts: &mut [ContentPart]) {
    for p in parts.iter_mut() {
        match p {
            ContentPart::Image { .. } => {
                *p = ContentPart::text(IMAGE_OMITTED_PLACEHOLDER);
            }
            ContentPart::ToolResult { content, .. } => {
                replace_images_with_placeholder(content);
            }
            _ => {}
        }
    }
}

fn clamp_original_to_auto(parts: &mut [ContentPart]) {
    for p in parts.iter_mut() {
        match p {
            ContentPart::Image { detail, .. } => {
                if *detail == ImageDetail::Original {
                    *detail = ImageDetail::Auto;
                }
            }
            ContentPart::ToolResult { content, .. } => clamp_original_to_auto(content),
            _ => {}
        }
    }
}

fn find_unsupported(parts: &[ContentPart]) -> Option<String> {
    for p in parts {
        match p {
            ContentPart::UnsupportedMedia { kind, detail } => {
                return Some(format!("{kind:?} media is not supported: {detail}"));
            }
            ContentPart::ToolResult { content, .. } => {
                if let Some(e) = find_unsupported(content) {
                    return Some(e);
                }
            }
            _ => {}
        }
    }
    None
}

/// Apply the shared media policy for the resolved model.
/// - UnsupportedMedia anywhere rejects the request.
/// - Image on system/assistant messages rejects the request.
/// - Vision model: pass through (detail `original` clamped to `auto`).
/// - Text-only model: latest-turn images reject; historical images are
///   replaced by the deterministic placeholder at the same position.
// True when the latest media-bearing turn (newest user message or the
// trailing tool-result batch) contains an image. Used to reroute
// text-only models to a vision model instead of rejecting the request.
pub fn latest_turn_has_image(req: &CompletionRequest) -> bool {
    latest_media_indices(req)
        .iter()
        .any(|&i| req.messages.get(i).is_some_and(msg_has_image))
}

pub fn apply(req: &mut CompletionRequest, vision: bool) -> Result<(), DomainError> {
    for m in &req.messages {
        if let Some(e) = find_unsupported(&m.parts) {
            return Err(DomainError::unsupported(format!(
                "{e}; send media as JPEG/PNG/GIF/WebP image or as text instead"
            )));
        }
        if !m.can_carry_media() && m.parts.iter().any(part_has_image) {
            return Err(DomainError::invalid(
                "image content is only allowed on user messages and tool results",
            ));
        }
    }

    let latest = latest_media_indices(req);

    if vision {
        for m in &mut req.messages {
            clamp_original_to_auto(&mut m.parts);
        }
        return Ok(());
    }

    // Text-only model.
    for (idx, m) in req.messages.iter().enumerate() {
        if !msg_has_image(m) {
            continue;
        }
        if latest.contains(&idx) {
            return Err(DomainError::ImageOnTextModel {
                model: req.model.clone(),
            });
        }
    }
    for (idx, m) in req.messages.iter_mut().enumerate() {
        if !latest.contains(&idx) && msg_has_image(m) {
            replace_images_with_placeholder(&mut m.parts);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use muse_router_domain::{ImageSource, Message};

    fn img_req() -> CompletionRequest {
        let mut r = CompletionRequest::new("muse-ember-1.1");
        r.messages = vec![
            Message::new(
                Role::User,
                vec![ContentPart::Image {
                    source: ImageSource::Url {
                        url: "https://x/y.png".into(),
                    },
                    detail: ImageDetail::Auto,
                }],
            ),
            Message::new(Role::Assistant, vec![ContentPart::text("nice")]),
            Message::new(Role::User, vec![ContentPart::text("and this?")]),
        ];
        r
    }

    #[test]
    fn historical_image_replaced_latest_turn_image_rejected() {
        let mut r = img_req();
        apply(&mut r, false).unwrap();
        assert_eq!(
            r.messages[0].parts[0],
            ContentPart::text(IMAGE_OMITTED_PLACEHOLDER)
        );

        let mut r2 = CompletionRequest::new("muse-ember-1.1");
        r2.messages = vec![Message::new(
            Role::User,
            vec![
                ContentPart::text("look"),
                ContentPart::Image {
                    source: ImageSource::Url {
                        url: "https://x/y.png".into(),
                    },
                    detail: ImageDetail::Auto,
                },
            ],
        )];
        let err = apply(&mut r2, false).unwrap_err();
        assert!(matches!(err, DomainError::ImageOnTextModel { .. }));
    }

    #[test]
    fn vision_passes_and_clamps_original() {
        let mut r = img_req();
        if let ContentPart::Image { detail, .. } = &mut r.messages[0].parts[0] {
            *detail = ImageDetail::Original;
        }
        apply(&mut r, true).unwrap();
        if let ContentPart::Image { detail, .. } = &r.messages[0].parts[0] {
            assert_eq!(*detail, ImageDetail::Auto);
        } else {
            panic!("expected image");
        }
    }

    #[test]
    fn unsupported_always_rejected() {
        let mut r = CompletionRequest::new("muse-spark-1.3");
        r.messages = vec![Message::new(
            Role::User,
            vec![ContentPart::UnsupportedMedia {
                kind: muse_router_domain::UnsupportedKind::Audio,
                detail: "input_audio".into(),
            }],
        )];
        assert!(apply(&mut r, true).is_err());
    }
}
