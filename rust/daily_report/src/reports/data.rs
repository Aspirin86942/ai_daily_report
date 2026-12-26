use crate::{
    infra::json::{digest, valid_hash},
    types::{valid_file_source_id, USABLE_EXCERPT},
    ReportError,
};
use chrono::{DateTime, Utc};
use daily_parsers::{contract::SourceRange, settings::ParseStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EvidenceRef {
    pub source_id: String,
    pub version_id: String,
    pub extraction_id: String,
    pub unit_id: String,
    pub side: String,
    pub raw_sha256: String,
    pub unit_sha256: String,
    pub quote: String,
    pub quote_sha256: String,
    pub unit_char_start: usize,
    pub input_start: usize,
    pub input_end: usize,
    pub ranges: Vec<SourceRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReportSource {
    pub source_id: String,
    pub source_kind: String,
    pub relative_path: Option<String>,
    pub extension: Option<String>,
    pub size_bytes: u64,
    pub modified_at_utc: Option<String>,
    pub observed_at_utc: String,
    pub content_sha256: Option<String>,
    pub excerpt_sha256: String,
    pub excerpt_chars: usize,
    #[serde(default)]
    pub model_chars: usize,
    pub parser_backend: Option<String>,
    pub worker_lane: Option<String>,
    pub parse_status: String,
    #[serde(default)]
    pub parse_truncated: bool,
    #[serde(default)]
    pub excerpt_truncated: bool,
    #[serde(default)]
    pub model_truncated: bool,
    #[serde(default)]
    pub coverage_limits: Value,
    pub reason: Option<String>,
    pub snapshot_ref: Option<String>,
}

// 预读标题和检索旧附件时先按原文定位。范围格式错误仍占据标题序号，不能提前过滤。
pub(crate) struct RawContext<'a> {
    pub(crate) text: &'a str,
    pub(crate) ranges: &'a Value,
}

impl ReportSource {
    // 来源类型决定读取和授权规则，保留编号用于定位引用。两者仅在校验后才互相对应。
    pub(crate) const USER_ID: &str = "user_input";
    pub(crate) const FILE_KIND: &str = "file";
    pub(super) const USER_KIND: &str = "user_statement";

    // 冻结的详细请求区分缺失与显式 null，保留未知键。发布校验另行严格解码。
    pub(crate) fn personal_context(&self) -> Option<&Value> {
        self.coverage_limits["personal"].get("context")
    }

    pub(crate) fn context_entries(&self) -> impl Iterator<Item = RawContext<'_>> {
        self.personal_context()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                Some(RawContext {
                    text: entry["text"].as_str()?,
                    ranges: &entry["ranges"],
                })
            })
    }

    pub fn user(text: &str, observed: DateTime<Utc>) -> Self {
        let hash = digest(text.as_bytes());
        Self {
            source_id: Self::USER_ID.into(),
            source_kind: Self::USER_KIND.into(),
            relative_path: None,
            extension: None,
            size_bytes: text.len() as u64,
            modified_at_utc: None,
            observed_at_utc: observed.to_rfc3339(),
            content_sha256: Some(hash.clone()),
            excerpt_sha256: hash,
            excerpt_chars: text.chars().count(),
            model_chars: 0,
            parser_backend: None,
            worker_lane: None,
            parse_status: ParseStatus::Success.as_str().into(),
            parse_truncated: false,
            excerpt_truncated: false,
            model_truncated: false,
            coverage_limits: json!({"evidence_audit":{"version":1,"primary_status":USABLE_EXCERPT,"secondary_tags":[]}}),
            reason: None,
            snapshot_ref: None,
        }
    }
    pub fn usable(&self) -> bool {
        self.parse_status == ParseStatus::Success.as_str()
            && self.excerpt_chars > 0
            && self.content_sha256.is_some()
            && self.coverage_limits["evidence_audit"]["primary_status"]
                .as_str()
                .is_none_or(|s| s == USABLE_EXCERPT)
    }
    pub fn unverified(&self) -> bool {
        self.coverage_limits["evidence_audit"]["text_unverified"] == true
            || self.coverage_limits["ocr"]["text_unverified"] == true
    }
    pub fn validate(&self) -> Result<(), ReportError> {
        let valid_identity = match self.source_kind.as_str() {
            Self::FILE_KIND => {
                valid_file_source_id(&self.source_id)
                    && self.relative_path.as_deref().is_some_and(relative)
            }
            Self::USER_KIND => self.source_id == Self::USER_ID && self.relative_path.is_none(),
            _ => false,
        };
        if !valid_identity
            || !ParseStatus::WIRE_LABELS.contains(&self.parse_status.as_str())
            || !valid_hash(&self.excerpt_sha256)
            || self.content_sha256.as_ref().is_some_and(|s| !valid_hash(s))
            || self.model_chars > self.excerpt_chars
            || !utc(&self.observed_at_utc)
            || self.modified_at_utc.as_ref().is_some_and(|s| !utc(s))
        {
            return Err(ReportError::new(
                "REPORT_SOURCE_INVALID",
                "报告来源身份、范围或时间无效",
            ));
        }
        Ok(())
    }
}

fn utc(text: &str) -> bool {
    DateTime::parse_from_rfc3339(text).is_ok_and(|t| t.offset().local_minus_utc() == 0)
}
fn relative(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(['/', '\\'])
        && !text.contains(':')
        && text.split(['/', '\\']).all(|p| !matches!(p, ".." | "."))
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoverageGap {
    pub code: String,
    pub message: String,
    pub source_id: Option<String>,
    pub relative_path: Option<String>,
    pub stage: String,
}
impl CoverageGap {
    pub fn new(code: &str, stage: &str, source: Option<&str>, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            source_id: source.map(str::to_owned),
            relative_path: None,
            stage: stage.into(),
        }
    }
}
