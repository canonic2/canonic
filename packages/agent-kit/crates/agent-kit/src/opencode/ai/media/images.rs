//! Private metadata for image responses. No SVG is executed or rendered.
use super::{Error, sdk};
use serde_json::Value;

fn normalize(asset: &mut sdk::MediaAsset) {
    if asset.media_type == "image/svg" {
        asset.media_type = "image/svg+xml".into();
    }
}

/// Normalize an SVG asset from a batch result without fetching the
/// source or replacing its provider-specific metadata.
#[must_use]
pub fn response(mut result: sdk::ImageResponse) -> sdk::ImageResponse {
    for image in &mut result.images {
        normalize(image);
    }
    result
}

/// Normalize partial and final image events. Leave other events unchanged.
#[must_use]
pub fn event(mut value: sdk::ImageEvent) -> sdk::ImageEvent {
    if let sdk::ImageEvent::Image { image, .. } | sdk::ImageEvent::ImagePartial { image, .. } =
        &mut value
    {
        normalize(image);
    }
    value
}

/// Preserve the SVG author's separate accounting under the provider's
/// native usage key. Supply only the same bounded, approved response
/// document from your transport. Call with the batch or finish event's
/// usage slot. The image token totals stay unchanged.
///
/// # Errors
/// Refuses invalid counters, missing provider identity and conflicting
/// usage for the same response.
pub fn svg_usage(
    provider: &str,
    document: &Value,
    usage: &mut Option<sdk::Usage>,
) -> Result<(), Error> {
    if provider.trim().is_empty() || !document.is_object() {
        return Err(Error::Route);
    }
    let invalid = Error::Provider { retryable: false };
    let svg = &document["svg_usage"];
    if svg.is_null() {
        return Ok(());
    }
    if !svg.is_object()
        || svg.get("model").is_some_and(|v| !v.is_string())
        || [
            "input_tokens",
            "output_tokens",
            "total_tokens",
            "reasoning_tokens",
        ]
        .iter()
        .any(|key| svg.get(*key).is_some_and(|v| !v.is_u64()))
    {
        return Err(invalid);
    }
    let fields = usage
        .get_or_insert_with(sdk::Usage::default)
        .native
        .get_or_insert_with(sdk::NativeMetadata::new)
        .entry(provider.to_owned())
        .or_default();
    if fields.get("svg_usage").is_some_and(|value| value != svg) {
        return Err(invalid);
    }
    fields.insert("svg_usage".into(), svg.clone());
    Ok(())
}
