use crate::contract::{ParsedContentAudit, ParserBackend};
use crate::settings::{TextParseProfile, Validate};
use serde_json::{value::RawValue, Value};
use std::borrow::Cow;
use std::fs::File;
use std::path::Path;
use std::time::Instant;

mod common;
mod daily_csv;
mod daily_text;
#[cfg(test)]
mod tests;
mod windows;

use daily_csv::audited_csv;
use daily_text::audited_text;
use windows::RawExcerpt;

use common::{check_time, preview_metadata};
pub use common::{
    is_attention_fact, text_segments, LightTextError, LightTextWarning, MAX_TEXT_WINDOW_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLightText {
    pub content: String,
    pub evidence_audit: ParsedContentAudit,
    pub parser_backend: String,
    pub truncated: bool,
    pub warnings: Vec<LightTextWarning>,
}

pub fn parse_light_text(
    file_path: &Path,
    file_type: &str,
    profile: &TextParseProfile,
    max_file_size_bytes: u64,
) -> Result<ParsedLightText, LightTextError> {
    parse(file_path, file_type, profile, max_file_size_bytes, None)
}

pub fn parse_light_text_until(
    file_path: &Path,
    file_type: &str,
    profile: &TextParseProfile,
    max_file_size_bytes: u64,
    deadline: Instant,
) -> Result<ParsedLightText, LightTextError> {
    parse(
        file_path,
        file_type,
        profile,
        max_file_size_bytes,
        Some(deadline),
    )
}

fn parse(
    file_path: &Path,
    file_type: &str,
    profile: &TextParseProfile,
    max_file_size_bytes: u64,
    deadline: Option<Instant>,
) -> Result<ParsedLightText, LightTextError> {
    profile
        .validate()
        .map_err(|_| LightTextError::InvalidProfile)?;
    let normalized_type = file_type.to_lowercase();
    if !ParserBackend::LightTextV2.supports(&normalized_type) {
        return Err(LightTextError::UnsupportedExtension);
    }
    check_time(deadline)?;
    let mut file = File::open(file_path).map_err(|_| LightTextError::ReadFailed)?;
    let metadata = file
        .metadata()
        .map_err(|_| LightTextError::MetadataFailed)?;
    if !metadata.is_file() {
        return Err(LightTextError::UnsupportedExtension);
    }
    if metadata.len() > max_file_size_bytes {
        return Err(LightTextError::FileTooLarge);
    }

    let windows = windows::read_excerpts(
        &mut file,
        metadata.len(),
        &normalized_type,
        profile,
        deadline,
    )?;
    let raw = &windows[0];
    let max_output_chars = profile.max_chars.min(profile.excerpt_max_chars);
    let (content, truncated, warning, evidence_audit) = match normalized_type.as_str() {
        ".json" => {
            let (content, truncated, warning) =
                build_json_content(raw, max_output_chars, deadline)?;
            let audit = ParsedContentAudit {
                read_ranges: Some(raw.byte_range().into_iter().collect()),
                usable_chars: Some(if raw.text.trim().is_empty() {
                    0
                } else {
                    content.chars().count() as u64
                }),
                ..ParsedContentAudit::default()
            };
            (content, truncated, warning, audit)
        }
        ".csv" => audited_csv(raw, max_output_chars, deadline)?,
        _ => audited_text(
            &windows,
            max_output_chars,
            normalized_type == ".log",
            None,
            deadline,
        )?,
    };
    check_time(deadline)?;
    Ok(ParsedLightText {
        content,
        evidence_audit,
        parser_backend: profile.backend.clone(),
        truncated,
        warnings: warning.into_iter().collect(),
    })
}

fn build_json_content(
    raw: &RawExcerpt,
    max_chars: u64,
    deadline: Option<Instant>,
) -> Result<(String, bool, Option<LightTextWarning>), LightTextError> {
    let payload = if raw.truncated {
        None
    } else {
        let normalized = normalize_json_for_preview(&raw.text, false);
        match serde_json::from_str::<Value>(&normalized) {
            Ok(value) => Some(value),
            Err(_) => {
                check_time(deadline)?;
                // Check the original number grammar with RawValue. The
                // placeholders only let Value validate the surrounding JSON.
                let bounded_numbers = normalize_json_for_preview(&normalized, true);
                serde_json::from_str::<Value>(&bounded_numbers).ok()
            }
        }
    };
    let warning = payload
        .is_none()
        .then_some(LightTextWarning::JsonPreviewFallback);
    let title = if matches!(payload, Some(Value::Object(_))) {
        "JSON object preview"
    } else {
        "JSON preview"
    };
    let detail = match payload {
        Some(Value::Object(values)) => {
            let mut keys: Vec<_> = values.keys().map(String::as_str).collect();
            keys.sort_unstable();
            format!("top_level_keys: {}", keys.join(", "))
        }
        Some(Value::Array(values)) => {
            format!("top_level_type: list\ntop_level_items: {}", values.len())
        }
        Some(Value::String(_)) => "top_level_type: str".into(),
        Some(Value::Number(_)) => format!("top_level_type: {}", python_json_number_type(&raw.text)),
        Some(Value::Bool(_)) => "top_level_type: bool".into(),
        Some(Value::Null) => "top_level_type: NoneType".into(),
        None => format!("warning: {}", LightTextWarning::JsonPreviewFallback.code()),
    };
    let render = |truncated| {
        let meta = preview_metadata(title, raw.source, truncated);
        limit_chars(format!("{meta}\n{detail}\n\n{}", raw.text), max_chars)
    };
    let (mut content, mut clipped) = render(raw.truncated);
    if clipped && !raw.truncated {
        (content, clipped) = render(true);
    }
    Ok((content, raw.truncated || clipped, warning))
}

fn normalize_json_for_preview(input: &str, replace_numbers: bool) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut output = String::new();
    let mut copied_until = 0;
    let mut index = 0;
    let mut in_string = false;
    let mut escaped = false;
    while index < bytes.len() {
        let start = index;
        let byte = bytes[start];
        index += 1;
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        if byte == b'"' {
            in_string = true;
            continue;
        }

        let constant = ["-Infinity", "Infinity", "NaN"]
            .into_iter()
            .find(|token| python_json_constant_at(input, start, token));
        let replacement = if let Some(token) = constant {
            index = start + token.len();
            "0.0"
        } else if replace_numbers && matches!(byte, b'-' | b'0'..=b'9') {
            index += bytes[index..]
                .iter()
                .take_while(|&&b| matches!(b, b'0'..=b'9' | b'e' | b'E' | b'.' | b'-' | b'+'))
                .count();
            if serde_json::from_str::<&RawValue>(&input[start..index]).is_err() {
                continue;
            }
            "0"
        } else {
            continue;
        };
        output.push_str(&input[copied_until..start]);
        output.push_str(replacement);
        copied_until = index;
    }
    if copied_until == 0 {
        Cow::Borrowed(input)
    } else {
        output.push_str(&input[copied_until..]);
        Cow::Owned(output)
    }
}

fn python_json_constant_at(input: &str, index: usize, token: &str) -> bool {
    let bytes = input.as_bytes();
    let token = token.as_bytes();
    if !bytes[index..].starts_with(token) {
        return false;
    }
    let before = bytes[..index]
        .iter()
        .rev()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace());
    let after = bytes[index + token.len()..]
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace());
    matches!(before, None | Some(b'[' | b',' | b':'))
        && matches!(after, None | Some(b',' | b']' | b'}'))
}

fn python_json_number_type(input: &str) -> &'static str {
    let value = input.trim();
    if matches!(value, "NaN" | "Infinity" | "-Infinity")
        || value.bytes().any(|byte| matches!(byte, b'.' | b'e' | b'E'))
    {
        "float"
    } else {
        "int"
    }
}

fn limit_chars(mut content: String, max_chars: u64) -> (String, bool) {
    let max_chars = usize::try_from(max_chars).unwrap_or(usize::MAX);
    let Some((cutoff, _)) = content.char_indices().nth(max_chars) else {
        return (content, false);
    };
    content.truncate(cutoff);
    (content, true)
}
