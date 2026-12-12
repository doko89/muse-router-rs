use base64::{Engine as _, engine::general_purpose::STANDARD};
use muse_router_application::RouterSettings;
use muse_router_domain::{DomainError, ImageDetail, ImageSource};
use std::net::IpAddr;

pub const ALLOWED_IMAGE_TYPES: &[&str] = &["image/jpeg", "image/png", "image/gif", "image/webp"];

/// Per-request cumulative inline-media budget.
#[derive(Debug)]
pub struct MediaBudget {
    remaining_total: usize,
    per_image: usize,
}

impl MediaBudget {
    pub fn new(settings: &RouterSettings) -> Self {
        Self {
            remaining_total: settings.max_media_bytes_total,
            per_image: settings.max_media_bytes_per_image,
        }
    }
    pub fn from_limits(per_image: usize, total: usize) -> Self {
        Self {
            remaining_total: total,
            per_image,
        }
    }
    fn charge(&mut self, decoded_len: usize) -> Result<(), DomainError> {
        if decoded_len > self.per_image {
            return Err(DomainError::invalid(format!(
                "image exceeds per-image size limit ({} bytes)",
                self.per_image
            )));
        }
        if decoded_len > self.remaining_total {
            return Err(DomainError::invalid(
                "total inline media size limit exceeded",
            ));
        }
        self.remaining_total -= decoded_len;
        Ok(())
    }
}

fn sniff_ok(media_type: &str, bytes: &[u8]) -> bool {
    match media_type {
        "image/jpeg" => {
            bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF
        }
        "image/png" => bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n",
        "image/gif" => bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// Validate + normalize an inline base64 image. Order: cheap size estimate
/// from the encoded length, strict decode, sniff vs declared media type.
pub fn validate_inline(
    media_type: &str,
    data_base64: &str,
    budget: &mut MediaBudget,
) -> Result<ImageSource, DomainError> {
    let mt = media_type.trim().to_ascii_lowercase();
    if !ALLOWED_IMAGE_TYPES.contains(&mt.as_str()) {
        return Err(DomainError::unsupported(format!(
            "image media type '{media_type}' is not supported; use JPEG, PNG, GIF, or WebP"
        )));
    }
    if data_base64.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(DomainError::invalid(
            "base64 image data must not contain whitespace",
        ));
    }
    // Cheap pre-decode bound: decoded length is at most len*3/4 (+ slack).
    let est = data_base64.len() * 3 / 4 + 3;
    let limit = budget.per_image.min(budget.remaining_total);
    if est > limit.saturating_add(64) {
        return Err(DomainError::invalid("image exceeds size limit"));
    }
    let decoded = STANDARD
        .decode(data_base64)
        .map_err(|_| DomainError::invalid("image data is not valid strict base64"))?;
    budget.charge(decoded.len())?;
    if !sniff_ok(&mt, &decoded) {
        return Err(DomainError::invalid(format!(
            "image bytes do not match declared media type '{mt}'"
        )));
    }
    // Re-encode canonically so upstream always receives canonical base64.
    let canonical = STANDARD.encode(&decoded);
    Ok(ImageSource::DataUrl {
        media_type: mt,
        data_base64: canonical,
    })
}

/// Parse a strict `data:<media-type>;base64,<data>` URI.
pub fn parse_data_uri(uri: &str, budget: &mut MediaBudget) -> Result<ImageSource, DomainError> {
    let rest = uri
        .strip_prefix("data:")
        .ok_or_else(|| DomainError::invalid("expected a data URI"))?;
    let (meta, data) = rest
        .split_once(',')
        .ok_or_else(|| DomainError::invalid("malformed data URI"))?;
    let mut parts = meta.split(';');
    let media_type = parts.next().unwrap_or("");
    let params: Vec<&str> = parts.collect();
    if params.len() != 1 || !params[0].eq_ignore_ascii_case("base64") {
        return Err(DomainError::invalid(
            "only data URIs of the form data:<media-type>;base64,<data> are accepted",
        ));
    }
    if media_type.is_empty() {
        return Err(DomainError::invalid("data URI is missing a media type"));
    }
    validate_inline(media_type, data, budget)
}

fn is_private_or_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Validate an image URL reference (router never downloads it).
pub fn validate_url(url: &str) -> Result<ImageSource, DomainError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| DomainError::invalid("image URL is not a valid URL"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err(DomainError::invalid("image URL must use http or https")),
    }
    if parsed.host_str().is_none() {
        return Err(DomainError::invalid("image URL must have a host"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(DomainError::invalid("image URL must not contain userinfo"));
    }
    let host = parsed.host_str().unwrap();
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = host.parse::<IpAddr>()
        && is_private_or_local_ip(ip)
    {
        return Err(DomainError::invalid(
            "image URL points to a local/private address; send the image as a data URI instead (the upstream cannot reach local addresses)",
        ));
    }
    Ok(ImageSource::Url {
        url: url.to_string(),
    })
}

/// Normalize a URL-or-data-URI image reference (OpenAI styles).
pub fn normalize_url_or_data_uri(
    value: &str,
    budget: &mut MediaBudget,
) -> Result<ImageSource, DomainError> {
    if value.starts_with("data:") {
        parse_data_uri(value, budget)
    } else {
        validate_url(value)
    }
}

pub fn normalize_detail(raw: Option<&str>) -> Result<ImageDetail, DomainError> {
    match raw {
        None => Ok(ImageDetail::Auto),
        Some(s) => ImageDetail::parse(s)
            .ok_or_else(|| DomainError::invalid(format!("unknown image detail '{s}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_b64() -> String {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend_from_slice(&[0u8; 32]);
        STANDARD.encode(v)
    }

    #[test]
    fn inline_sniff_and_mismatch() {
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        assert!(validate_inline("image/png", &png_b64(), &mut b).is_ok());
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        let err = validate_inline("image/jpeg", &png_b64(), &mut b).unwrap_err();
        assert!(err.to_string().contains("do not match"));
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        assert!(validate_inline("image/heic", &png_b64(), &mut b).is_err());
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        assert!(validate_inline("image/png", "!!!not-base64!!!", &mut b).is_err());
    }

    #[test]
    fn data_uri_strict_shape() {
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        assert!(parse_data_uri(&format!("data:image/png;base64,{}", png_b64()), &mut b).is_ok());
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        assert!(
            parse_data_uri(
                &format!("data:image/png;charset=x;base64,{}", png_b64()),
                &mut b
            )
            .is_err()
        );
        let mut b = MediaBudget::from_limits(1 << 20, 1 << 20);
        assert!(parse_data_uri(&format!("data:image/png,{}", png_b64()), &mut b).is_err());
    }

    #[test]
    fn url_rules() {
        assert!(validate_url("https://example.com/a.png").is_ok());
        assert!(validate_url("http://127.0.0.1/a.png").is_err());
        assert!(validate_url("http://192.168.1.1/a.png").is_err());
        assert!(validate_url("http://10.0.0.5/a.png").is_err());
        assert!(validate_url("http://user:pass@example.com/a.png").is_err());
        assert!(validate_url("ftp://example.com/a.png").is_err());
        assert!(validate_url("https://[::1]/a.png").is_err());
    }

    #[test]
    fn size_limits_enforced() {
        let mut b = MediaBudget::from_limits(8, 100);
        assert!(validate_inline("image/png", &png_b64(), &mut b).is_err());
    }
}
