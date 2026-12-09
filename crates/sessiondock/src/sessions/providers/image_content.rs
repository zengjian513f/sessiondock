//! Typed image extraction before native content becomes public text or JSON.
use std::borrow::Cow;

use super::{MediaContext, Skipped};
use crate::media::NativeImage;
use serde_json::Value;

pub(super) fn native_image(
    value: &Value,
    context: Option<&MediaContext<'_>>,
) -> Option<NativeImage> {
    if let Some(image) = context.and_then(|context| context.lookup(value)) {
        return Some(image);
    }
    NativeImage::from_block(value)
}

pub(super) fn image_shape(value: &Value) -> bool {
    matches!(
        value["type"].as_str(),
        Some("image" | "input_image" | "image_url")
    ) || value.get("image_url").is_some()
        || (value["type"] == "file"
            && ["media_type", "mime_type", "mimeType"].iter().any(|key| {
                value["file"][*key]
                    .as_str()
                    .is_some_and(|mime| mime.starts_with("image/"))
                    || value[*key]
                        .as_str()
                        .is_some_and(|mime| mime.starts_with("image/"))
            }))
}

fn is_pure_text_content(value: &Value, context: Option<&MediaContext<'_>>) -> bool {
    if context.and_then(|ctx| ctx.lookup(value)).is_some() {
        return false;
    }
    match value {
        Value::Null | Value::String(_) | Value::Bool(_) | Value::Number(_) => true,
        Value::Object(_) => {
            value.get("image_url").is_none()
                && matches!(
                    value["type"].as_str(),
                    Some("text" | "input_text" | "output_text" | "summary_text")
                )
        }
        Value::Array(items) => items.iter().all(|item| is_pure_text_content(item, context)),
    }
}

pub(super) fn parts_with_media(
    value: &Value,
    context: Option<&MediaContext<'_>>,
    skipped: &mut Skipped,
) -> Result<(String, Vec<NativeImage>), String> {
    if is_pure_text_content(value, context) {
        return Ok((super::text_parts(value, skipped)?, Vec::new()));
    }
    let had_image = contains_image(value);
    let (value, media) = sanitize_with_media(value, context);
    let text = super::text_parts(&value, skipped)?;
    Ok((
        if text.is_empty() && had_image {
            "[图片]".into()
        } else {
            placeholder(text, &media)
        },
        media,
    ))
}

fn contains_image(value: &Value) -> bool {
    image_shape(value)
        || value
            .as_array()
            .is_some_and(|items| items.iter().any(contains_image))
}

pub(super) fn codex_parts_with_media(
    value: &Value,
    context: Option<&MediaContext<'_>>,
    skipped: &mut Skipped,
) -> Result<(String, Vec<NativeImage>), String> {
    let wrappers = super::envelopes::codex_hidden_parts(value);
    if wrappers.is_empty() {
        return parts_with_media(value, context, skipped);
    }
    let mut media = Vec::new();
    let mut cleaned = Vec::new();
    for (i, part) in value.as_array().unwrap().iter().enumerate() {
        // Visit the original image nodes, not a cloned content array: lazy
        // image spans are keyed to these nodes and carry media authority.
        if !wrappers.contains(&i)
            && let Some(part) = clean(part, &mut media, context)
        {
            cleaned.push(part);
        }
    }
    let text = super::text_parts(&Value::Array(cleaned), skipped)?;
    Ok((
        if text.is_empty() && !media.is_empty() {
            "[图片]".into()
        } else {
            text
        },
        media,
    ))
}

pub(super) fn placeholder(text: String, media: &[NativeImage]) -> String {
    if text.is_empty() && !media.is_empty() {
        "[图片]".into()
    } else {
        text
    }
}

fn sanitize_with_media(
    value: &Value,
    context: Option<&MediaContext<'_>>,
) -> (Value, Vec<NativeImage>) {
    let mut media = Vec::new();
    let cleaned = clean(value, &mut media, context).unwrap_or_else(|| Value::Array(Vec::new()));
    (cleaned, media)
}

pub(super) fn tool_wrapper(value: &Value) -> bool {
    tool_wrapper_with_media(value, None)
}
pub(super) fn tool_wrapper_with_media(value: &Value, context: Option<&MediaContext<'_>>) -> bool {
    if !value.is_object() || value.get("type").is_some() {
        return false;
    }
    let Some(items) = value["content"].as_array() else {
        return false;
    };
    value["isError"].is_boolean()
        || (!items.is_empty()
            && items.iter().all(|part| {
                matches!(
                    part["type"].as_str(),
                    Some("text" | "input_text" | "output_text" | "summary_text")
                ) || image_shape(part)
                    || context.and_then(|context| context.lookup(part)).is_some()
            }))
}

/// Borrowed fast path for `sanitize_tool_with_media`: avoids cloning text-only
/// tool output values and MCP text wrappers when no inline or sidecar media is
/// present.
pub(super) fn sanitize_tool_cow<'a>(
    value: &'a Value,
    context: Option<&MediaContext<'_>>,
) -> Result<(Cow<'a, Value>, Vec<NativeImage>), String> {
    if is_pure_text_content(value, context) {
        return Ok((Cow::Borrowed(value), Vec::new()));
    }
    if tool_wrapper_with_media(value, context)
        && context.and_then(|ctx| ctx.lookup(value)).is_none()
        && is_pure_text_content(&value["content"], context)
    {
        super::text_parts(&value["content"], &mut Skipped::default())?;
        return Ok((Cow::Borrowed(value), Vec::new()));
    }
    let (cleaned, media) = sanitize_tool_with_media(value, context)?;
    Ok((Cow::Owned(cleaned), media))
}

/// MCP's structural tool-output wrapper is distinct from arbitrary JSON fields
/// or JSON text. Visit only its content array, never structuredContent/metadata.
pub(super) fn sanitize_tool_with_media(
    value: &Value,
    context: Option<&MediaContext<'_>>,
) -> Result<(Value, Vec<NativeImage>), String> {
    if !tool_wrapper_with_media(value, context) {
        return Ok(sanitize_with_media(value, context));
    }
    let had_image = contains_image(&value["content"]);
    let (mut content, media) = sanitize_with_media(&value["content"], context);
    if content.as_array().is_some_and(Vec::is_empty) && (!media.is_empty() || had_image) {
        // Retain the recognized MCP wrapper after removing its image-only
        // content. An ordinary business {content:[]} is still not a wrapper.
        content = serde_json::json!([{"type":"text","text":""}]);
    }
    // Early hard-failure check only (non-string text, invalid shapes); unknown
    // non-image blocks are counted once by the caller's text projection.
    super::text_parts(&content, &mut Skipped::default())?;
    let mut wrapper = value.clone();
    wrapper["content"] = content;
    Ok((wrapper, media))
}

fn clean(
    value: &Value,
    media: &mut Vec<NativeImage>,
    context: Option<&MediaContext<'_>>,
) -> Option<Value> {
    // Only native block boundaries carry media authority. Text (including JSON
    // tutorials and literal data URLs) and arbitrary object fields are data.
    if matches!(
        value["type"].as_str(),
        Some("text" | "input_text" | "output_text" | "summary_text")
    ) {
        return Some(value.clone());
    }
    if let Some(image) = native_image(value, context) {
        media.push(image);
        // Images are private typed payloads, not additional text lines. The
        // public message adds one placeholder only if no real text remains.
        return None;
    }
    if image_shape(value) {
        return None;
    }
    match value {
        Value::Array(items) => {
            let before = media.len();
            let cleaned = items
                .iter()
                .filter_map(|item| clean(item, media, context))
                .collect::<Vec<_>>();
            if cleaned.is_empty() && media.len() > before {
                None
            } else {
                Some(Value::Array(cleaned))
            }
        }
        _ => Some(value.clone()),
    }
}
