use crate::reports::{
    data::{CoverageGap, EvidenceRef, ReportSource},
    template::{environment, normalize_newlines},
};
use crate::{
    infra::json::{digest, valid_hash},
    types::{parse_date, utc_window, RunContext, DEFAULT_SCOPE_ID, DEFAULT_TIMEZONE},
    ReportError,
};
use chrono::{DateTime, Utc};
use daily_parsers::contract::SourceRange;
use minijinja::{Environment, Template, Value};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;

pub use crate::types::{MAX_FILE_CHARS, MAX_USER_CHARS};
pub const MAX_INPUT_CHARS: usize = MAX_FILE_CHARS + MAX_USER_CHARS;
pub const MAX_BODY_CHARS: usize = 20_000;
pub const MAX_ITEMS: usize = 10;
// Historical v5 reports retain their original validation limits.
pub const MAX_SUMMARY_CHARS: usize = 600;
pub const MAX_SUMMARY_ITEMS: usize = 5;
/// New personal plans keep at most five items while allowing the documented body bound.
pub const MAX_SUMMARY_CHARS_EXTENDED: usize = 1_500;
/// 旧版报告需要沿用当时的裁剪边界，以便重放原始发布字节。
pub const HISTORICAL_REPORT_BYTES: usize = 1_000_000;
/// 当前正文和独立依据附件合计的 UTF-8 字节上限。
pub const MAX_REPORT_BYTES: usize = 10_000_000;
/// One detailed title must fit the overview even when it stands alone.
pub const MAX_OVERVIEW_CHARS: usize = 160;
pub const TEMPLATE: &str = include_str!("../../../../../templates/personal_daily_template_v5.md");
pub const SCAN_TEMPLATE: &str =
    include_str!("../../../../../templates/personal_daily_scan_template_v5.md");
pub const DETAILED_SCAN_TEMPLATE: &str =
    include_str!("../../../../../templates/personal_daily_scan_template_v6.md");
macro_rules! active_template {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!("../../../../../templates/", $name)),
        )
    };
}
pub(crate) const DAILY_PROMPT: (&str, &str) = active_template!("daily_prompt.md");
pub(crate) const DAILY_COMPACT_PROMPT: (&str, &str) = active_template!("daily_compact_prompt.md");
pub(crate) const DAILY_RENDER_TEMPLATE: (&str, &str) = active_template!("daily_render_template.md");
pub const SCAN_TEMPLATE_V7: &str = DAILY_RENDER_TEMPLATE.1;
pub(super) const ATTACHMENT_REDUCED: &str = "PERSONAL_EVIDENCE_REDUCED";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Material {
    pub source: ReportSource,
    pub text: String,
    pub evidence: Vec<EvidenceRef>,
    pub priority: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionSummary {
    pub observed_files: u64,
    pub inspected_files: u64,
    pub selected_files: u64,
    pub selected_chars: usize,
    pub incomplete_inventory: bool,
    pub omissions: BTreeMap<String, u64>,
    pub omitted_paths: Vec<String>,
}

/// 省略原因属于选择摘要。沿用历史标签，未知分类仍可保存在字符串计数表中。
pub(crate) mod omission {
    pub const BUDGET: &str = "budget";
    pub const READ_FAILED: &str = "read_failed";
    pub const OFFICE_CONTENT_MISSING: &str = "office_content_missing";
    pub const OCR_BUDGET: &str = "ocr_budget";
    pub const FILE_SIZE_POLICY: &str = "file_size_policy";
    pub const COMPARISON_UNAVAILABLE: &str = "comparison_unavailable";
    pub const NO_USABLE_TEXT: &str = "no_usable_text";
    pub const OUT_OF_SCOPE: &str = "out_of_scope";
}

impl SelectionSummary {
    pub fn omit(&mut self, reason: &str, path: &str) {
        *self.omissions.entry(reason.into()).or_default() += 1;
        if self.omitted_paths.len() < 10 && !self.omitted_paths.iter().any(|p| p == path) {
            self.omitted_paths.push(path.into());
        }
    }
    /// 请求规划可能从已冻结的摘要继续累加，保留历史上限并在溢出前拒绝改写。
    pub(crate) fn omit_request_block(&mut self, path: &str) -> Result<(), ReportError> {
        if self.omissions.get(omission::BUDGET) == Some(&u64::MAX) {
            return Err(ReportError::new(
                "PERSONAL_REPORT_INVALID",
                "预算省略材料计数超出范围",
            ));
        }
        self.omit(omission::BUDGET, path);
        Ok(())
    }

    pub fn partial(&self) -> bool {
        self.incomplete_inventory
            || [
                omission::BUDGET,
                omission::READ_FAILED,
                omission::OFFICE_CONTENT_MISSING,
                omission::OCR_BUDGET,
                omission::FILE_SIZE_POLICY,
                omission::COMPARISON_UNAVAILABLE,
                omission::NO_USABLE_TEXT,
            ]
            .iter()
            .any(|key| self.omissions.get(*key).is_some_and(|n| *n > 0))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub materials: Vec<Material>,
    pub summary: SelectionSummary,
    pub gaps: Vec<CoverageGap>,
}

impl Selection {
    pub(crate) fn from_user_note(text: String, observed: DateTime<Utc>) -> Self {
        let mut selection = Self::default();
        if !text.is_empty() {
            let source = ReportSource::user(&text, observed);
            selection.summary.selected_chars = source.excerpt_chars;
            selection.materials.push(Material {
                source,
                text,
                evidence: vec![],
                priority: 0,
            });
        }
        selection
    }

    pub(crate) fn sources(&self) -> impl Iterator<Item = &ReportSource> {
        self.materials.iter().map(|material| &material.source)
    }

    pub(crate) fn validate_admission(&self) -> Result<(), ReportError> {
        self.validate_with_limits(MAX_FILE_CHARS, MAX_INPUT_CHARS)
    }

    // 旧格式回放时保留原有的文件和人工补充边界。
    pub(crate) fn validate_historical(&self, admission: bool) -> Result<(), ReportError> {
        let files = crate::types::HISTORICAL_FILE_CHARS;
        let total = files + MAX_USER_CHARS;
        self.validate_with_limits(if admission { files } else { total }, total)
    }

    pub fn validate(&self) -> Result<(), ReportError> {
        self.validate_with_limits(MAX_INPUT_CHARS, MAX_INPUT_CHARS)
    }

    fn validate_with_limits(
        &self,
        file_limit: usize,
        total_limit: usize,
    ) -> Result<(), ReportError> {
        let mut ids = BTreeSet::new();
        let (mut file_chars, mut user_chars) = (0, 0);
        for material in &self.materials {
            let source = &material.source;
            source.validate()?;
            if !ids.insert(&source.source_id) || !matches_excerpt(source, &material.text) {
                return Err(invalid("选入材料身份或正文不一致"));
            }
            if source.source_kind == ReportSource::FILE_KIND {
                if join_evidence_quotes(&material.evidence) != material.text {
                    return Err(invalid("来源缺少独立依据"));
                }
                file_chars += source.excerpt_chars;
            } else {
                user_chars = source.excerpt_chars;
            }
            validate_evidence(source, &material.evidence)?;
            if user_chars > MAX_USER_CHARS {
                return Err(ReportError::new(
                    "USER_INPUT_TOO_LARGE",
                    "单日补充最多 2,000 字",
                ));
            }
        }
        if file_chars > file_limit
            || self.summary.selected_chars > total_limit
            || file_chars + user_chars != self.summary.selected_chars
            || self.summary.omitted_paths.len() > 10
        {
            return Err(invalid("选入材料超过范围或字符统计不一致"));
        }
        Ok(())
    }
    pub fn user_notes(&self) -> String {
        self.materials
            .iter()
            .find(|m| m.source.source_id == ReportSource::USER_ID)
            .map(|m| m.text.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Progress,
    Attention,
    NextStep,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StatementKind {
    Observed,
    UserStatement,
    Uncertain,
    Suggestion,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalItem {
    pub title: String,
    pub text: String,
    pub kind: ItemKind,
    pub statement_kind: StatementKind,
    pub source_ids: Vec<String>,
}

pub fn validate_items(items: &[PersonalItem], sources: &[ReportSource]) -> Result<(), ReportError> {
    validate_item_sources(items, &source_map(sources.iter()))
}

pub(crate) fn source_map<'a>(
    sources: impl Iterator<Item = &'a ReportSource>,
) -> BTreeMap<&'a str, &'a ReportSource> {
    sources
        .map(|source| (source.source_id.as_str(), source))
        .collect()
}

pub(crate) fn validate_item_sources(
    items: &[PersonalItem],
    by_id: &BTreeMap<&str, &ReportSource>,
) -> Result<(), ReportError> {
    for item in items {
        if item.title.trim().is_empty() || item.text.trim().is_empty() || item.source_ids.is_empty()
        {
            return Err(invalid("事项缺少文字或来源"));
        }
        let mut seen = BTreeSet::new();
        for id in &item.source_ids {
            let source = by_id
                .get(id.as_str())
                .ok_or_else(|| invalid("事项引用未知来源"))?;
            if !seen.insert(id) || !source.usable() {
                return Err(invalid("事项引用重复或不可用来源"));
            }
            if item.statement_kind == StatementKind::Observed
                && (source.unverified() || source.source_kind == ReportSource::USER_KIND)
            {
                return Err(invalid("未确认材料或用户陈述不能标为确定观察"));
            }
        }
        if item.statement_kind == StatementKind::UserStatement
            && !item.source_ids.iter().any(|id| id == ReportSource::USER_ID)
        {
            return Err(invalid("用户陈述缺少用户来源"));
        }
    }
    Ok(())
}

pub(super) fn cited_ids(items: &[PersonalItem]) -> BTreeSet<&str> {
    items
        .iter()
        .flat_map(|item| item.source_ids.iter().map(String::as_str))
        .collect()
}

pub fn body_chars(items: &[PersonalItem]) -> usize {
    items
        .iter()
        .map(|i| i.title.chars().count() + i.text.chars().count())
        .sum()
}

fn join_evidence_quotes(refs: &[EvidenceRef]) -> Cow<'_, str> {
    if let [only] = refs {
        return Cow::Borrowed(&only.quote);
    }
    refs.iter()
        .map(|r| r.quote.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
        .into()
}

fn matches_excerpt(source: &ReportSource, text: &str) -> bool {
    text.chars().count() == source.excerpt_chars && digest(text.as_bytes()) == source.excerpt_sha256
}

fn validate_evidence(source: &ReportSource, refs: &[EvidenceRef]) -> Result<(), ReportError> {
    if source.source_kind == ReportSource::USER_KIND {
        if !refs.is_empty() || source.content_sha256.as_ref() != Some(&source.excerpt_sha256) {
            return Err(invalid("用户原文或来源不一致"));
        }
        return Ok(());
    }
    if refs.is_empty() {
        return Err(invalid("来源缺少独立依据"));
    }
    let mut offset = 0;
    for r in refs {
        if r.source_id != source.source_id
            || !matches!(r.side.as_str(), "before" | "after" | "current")
            || !valid_hash(&r.raw_sha256)
            || !valid_hash(&r.unit_sha256)
            || r.quote.is_empty()
            || if refs.len() == 1 {
                source.excerpt_sha256 != r.quote_sha256
            } else {
                digest(r.quote.as_bytes()) != r.quote_sha256
            }
            || r.unit_sha256 != r.quote_sha256
            || r.unit_char_start != 0
            || matches!(r.side.as_str(), "after" | "current")
                && source.content_sha256.as_deref() != Some(&r.raw_sha256)
            || r.input_start != offset
            || r.input_end != offset + r.quote.chars().count()
            // Parser-generated headings have no original row/page range. Their
            // exact text remains bound to the archived unit and its fingerprints.
            || r.ranges.iter().any(|range| range.validate().is_err())
            || r.version_id.is_empty()
            || r.extraction_id.is_empty()
            || r.unit_id.is_empty()
        {
            return Err(invalid("原文引用的位置或指纹不一致"));
        }
        offset = r.input_end + 2;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceAttachment {
    pub markdown: String,
    pub sha256: String,
}

fn valid_published_markdown(markdown: &str) -> bool {
    !markdown.is_empty() && !markdown.contains('\r') && !markdown.starts_with('\u{feff}')
}

impl EvidenceAttachment {
    pub(super) fn new(markdown: String) -> Self {
        Self {
            sha256: digest(markdown.as_bytes()),
            markdown,
        }
    }

    pub fn link(&self, date: &str) -> String {
        Self::link_for(date, &self.sha256)
    }

    fn link_for(date: &str, hash: &str) -> String {
        format!("attachments/{date}.{hash}.md")
    }

    pub(crate) fn is_valid_link(link: &str, date: &str) -> bool {
        link.rsplit('.')
            .nth(1)
            .is_some_and(|hash| valid_hash(hash) && link == Self::link_for(date, hash))
    }

    pub(crate) fn placeholder_link(date: &str) -> String {
        Self::link_for(date, &"0".repeat(64))
    }

    pub fn validate(&self) -> Result<(), ReportError> {
        if !valid_published_markdown(&self.markdown)
            || self.markdown.len() > MAX_REPORT_BYTES
            || digest(self.markdown.as_bytes()) != self.sha256
        {
            return Err(invalid("依据附件内容或指纹无效"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalReport {
    pub schema_version: u32,
    pub report_kind: String,
    pub date: String,
    pub scope_id: String,
    pub root_alias: String,
    pub timezone: String,
    pub window_start_utc: String,
    pub window_end_utc: String,
    pub generated_at: String,
    pub quality: String,
    pub sources: Vec<ReportSource>,
    pub items: Vec<PersonalItem>,
    pub evidence: BTreeMap<String, Vec<EvidenceRef>>,
    pub selection: SelectionSummary,
    pub gaps: Vec<CoverageGap>,
    pub user_notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_attachment: Option<EvidenceAttachment>,
}

// 完整报告必须能解析每个共享块。模型请求可能跳过首块，不能在请求子集上做此检查。
fn validate_file_metadata(
    source: &ReportSource,
    preceding: &BTreeMap<&str, &ReportSource>,
) -> Result<(), ReportError> {
    let limits = &source.coverage_limits;
    let personal = &limits["personal"];
    let owner = personal["file_source_id"]
        .as_str()
        .and_then(|id| preceding.get(id));
    if limits.get("shared_file_metadata").is_none()
        && owner.is_none_or(|file| file.coverage_limits["shared_file_metadata"] != true)
    {
        return Ok(());
    }
    let mismatch = || invalid("材料块缺少匹配的文件级元数据");
    if limits["shared_file_metadata"] != true || source.source_kind != ReportSource::FILE_KIND {
        return Err(mismatch());
    }
    if personal["file_source_id"] == source.source_id && limits["scan_admission"].is_object() {
        return Ok(());
    }
    let file = owner.ok_or_else(mismatch)?;
    let full = &file.coverage_limits;
    if full["shared_file_metadata"] != true
        || !full["scan_admission"].is_object()
        || full["personal"]["file_source_id"] != file.source_id
        || full["personal"]["absolute_path"] != personal["absolute_path"]
        || file.relative_path != source.relative_path
        || file.content_sha256 != source.content_sha256
        || file.parser_backend != source.parser_backend
        || file.worker_lane != source.worker_lane
        || file.unverified() != source.unverified()
        || [
            "primary_status",
            "parser_version",
            "detected_format",
            "secondary_tags",
            "text_unverified",
        ]
        .iter()
        .any(|key| full["evidence_audit"].get(*key) != limits["evidence_audit"].get(*key))
    {
        return Err(mismatch());
    }
    Ok(())
}

impl PersonalReport {
    pub fn from_selection(context: &RunContext, root_alias: &str, selection: &Selection) -> Self {
        Self::from_owned_selection(context, root_alias, selection.clone())
    }

    pub(crate) fn from_owned_selection(
        context: &RunContext,
        root_alias: &str,
        selection: Selection,
    ) -> Self {
        let user_notes = selection.user_notes();
        let mut sources = Vec::with_capacity(selection.materials.len());
        let mut evidence = BTreeMap::new();
        for material in selection.materials {
            if material.source.source_kind == ReportSource::FILE_KIND {
                evidence.insert(material.source.source_id.clone(), material.evidence);
            }
            sources.push(material.source);
        }
        Self {
            schema_version: 5,
            report_kind: "personal_daily".into(),
            date: context.target_date.to_string(),
            scope_id: context.scope_id.clone(),
            root_alias: root_alias.into(),
            timezone: context.timezone.clone(),
            window_start_utc: context.window_start_utc.to_rfc3339(),
            window_end_utc: context.window_end_utc.to_rfc3339(),
            generated_at: context.started_at.to_rfc3339(),
            quality: if sources.is_empty()
                && selection.gaps.is_empty()
                && !selection.summary.partial()
            {
                "no_changes"
            } else {
                "partial"
            }
            .into(),
            sources,
            items: vec![],
            evidence,
            selection: selection.summary,
            gaps: selection.gaps,
            user_notes,
            evidence_attachment: None,
        }
    }

    pub fn output_bytes(&self, markdown: &str) -> usize {
        markdown.len()
            + self
                .evidence_attachment
                .as_ref()
                .map_or(0, |a| a.markdown.len())
    }

    pub(crate) fn references(&self, source: &ReportSource) -> &[EvidenceRef] {
        self.evidence
            .get(&source.source_id)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn validate(&self) -> Result<(), ReportError> {
        if let Some(attachment) = &self.evidence_attachment {
            if self.schema_version == 6 && attachment.markdown.len() > MAX_REPORT_BYTES {
                return Err(too_large());
            }
            attachment.validate()?;
            if self.schema_version == 5
                && (self.items.len() > MAX_SUMMARY_ITEMS
                    || body_chars(&self.items) > MAX_SUMMARY_CHARS_EXTENDED)
            {
                return Err(invalid("个人日报正文最多 1,500 字、5 个重点"));
            }
        }
        self.validate_content()?;
        if self.schema_version == 6 {
            let minimum = self
                .items
                .iter()
                .fold(self.output_bytes(""), |bytes, item| {
                    bytes
                        .saturating_add(item.title.len())
                        .saturating_add(item.text.len())
                });
            if minimum > MAX_REPORT_BYTES {
                return Err(too_large());
            }
        }
        Ok(())
    }

    pub(super) fn validate_content(&self) -> Result<(), ReportError> {
        if self.schema_version == 6
            && self
                .items
                .iter()
                .any(|item| item.title.chars().count() > MAX_OVERVIEW_CHARS)
        {
            return Err(invalid("详细日报事项标题最多 160 个字符"));
        }
        let window = utc_window(parse_date(&self.date)?)?;
        let utc = |s: &str| {
            DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|t| t.with_timezone(&Utc))
        };
        if !matches!(self.schema_version, 5 | 6)
            || self.report_kind != "personal_daily"
            || self.scope_id != DEFAULT_SCOPE_ID
            || self.timezone != DEFAULT_TIMEZONE
            || self.root_alias.is_empty()
            || self.root_alias.chars().count() > 64
            || utc(&self.window_start_utc) != Some(window.0)
            || utc(&self.window_end_utc) != Some(window.1)
            || utc(&self.generated_at).is_none()
            || !matches!(self.quality.as_str(), "complete" | "partial" | "no_changes")
            || self.schema_version == 5
                && (self.items.len() > MAX_ITEMS
                    || body_chars(&self.items) > MAX_SUMMARY_CHARS_EXTENDED)
            || self.user_notes.chars().count() > MAX_USER_CHARS
        {
            return Err(invalid("日报日期、格式或篇幅无效"));
        }
        let mut sources = BTreeMap::new();
        for source in &self.sources {
            source.validate()?;
            if self.schema_version == 6 {
                block_context(source)?;
                validate_file_metadata(source, &sources)?;
            }
            if sources.insert(source.source_id.as_str(), source).is_some() {
                return Err(invalid("来源编号重复"));
            }
            let refs = self.references(source);
            let text = if source.source_kind == ReportSource::USER_KIND {
                Cow::Borrowed(self.user_notes.as_str())
            } else {
                join_evidence_quotes(refs)
            };
            if !matches_excerpt(source, &text) {
                return Err(invalid("长期依据与来源指纹不一致"));
            }
            validate_evidence(source, refs)?;
        }
        if self
            .evidence
            .keys()
            .any(|id| !sources.contains_key(id.as_str()))
            || !self.user_notes.is_empty() && !sources.contains_key(ReportSource::USER_ID)
            || self.quality == "no_changes"
                && (!self.items.is_empty()
                    || !self.sources.is_empty()
                    || !self.gaps.is_empty()
                    || self.selection.partial())
            || self.quality == "complete" && (!self.gaps.is_empty() || self.selection.partial())
        {
            return Err(invalid("日报来源或质量状态不一致"));
        }
        validate_item_sources(&self.items, &sources)
    }

    pub(crate) fn validate_saved(&self) -> Result<(), ReportError> {
        self.validate()?;
        if self.schema_version == 6 && self.evidence_attachment.is_none() {
            return Err(invalid("已保存的详细日报缺少依据附件"));
        }
        Ok(())
    }

    pub(crate) fn validate_output(&self, markdown: &str) -> Result<(), ReportError> {
        self.validate_saved()?;
        if self.schema_version == 6 && !valid_published_markdown(markdown) {
            return Err(invalid("已保存的详细日报正文格式无效"));
        }
        self.validate_output_size(markdown.len() as u64)?;
        if let Some(attachment) = &self.evidence_attachment {
            validate_attachment_link(markdown, &attachment.link(&self.date))?;
        }
        Ok(())
    }

    pub(crate) fn validate_output_size(&self, markdown_bytes: u64) -> Result<(), ReportError> {
        let limit = if self.schema_version == 5 {
            HISTORICAL_REPORT_BYTES
        } else {
            MAX_REPORT_BYTES
        };
        if markdown_bytes.saturating_add(self.output_bytes("") as u64) > limit as u64 {
            return Err(too_large());
        }
        Ok(())
    }

    /// Keep whole items and all their evidence together when reducing the output.
    pub fn retain_cited(&mut self) {
        let ids = cited_ids(&self.items);
        self.sources
            .retain(|s| ids.contains(s.source_id.as_str()) || s.source_id == ReportSource::USER_ID);
        self.evidence.retain(|id, _| ids.contains(id.as_str()));
    }
}

pub(crate) fn source_label(index: usize) -> String {
    format!("S{:03}", index + 1)
}

pub(super) fn group_index<K: Eq + Hash>() -> impl FnMut(K) -> usize {
    let mut positions = HashMap::new();
    move |key| {
        let next = positions.len();
        *positions.entry(key).or_insert(next)
    }
}

pub(super) fn compile_template(template: &str) -> Result<Template<'_, '_>, ReportError> {
    // 共用只读过滤器与历史方法。每次按本次冻结的字符串编译，不注册或缓存用户模板。
    static ENV: std::sync::LazyLock<Environment<'static>> = std::sync::LazyLock::new(environment);
    ENV.template_from_str(template)
        .map_err(|_| invalid("个人日报模板无效"))
}

pub(super) fn fragment(template: &Template<'_, '_>, view: Value) -> Result<String, ReportError> {
    let text = template
        .render(view)
        .map_err(|_| invalid("个人日报排版失败"))?;
    Ok(format!("{}\n", normalize_newlines(&text).trim_end()))
}

pub(super) fn literal_search(rendered: &str) -> impl FnMut(&str) -> bool + '_ {
    let mut rest = rendered;
    move |literal| {
        if let Some((_, tail)) = rest.split_once(literal) {
            rest = tail;
            true
        } else {
            rendered.contains(literal)
        }
    }
}

pub(super) fn validate_attachment_link(markdown: &str, link: &str) -> Result<(), ReportError> {
    if !markdown.contains(&format!("]({link})")) {
        return Err(invalid("正文缺少完整依据附件链接"));
    }
    Ok(())
}

pub(crate) fn material_labels<'a>(
    sources: impl IntoIterator<Item = &'a ReportSource>,
) -> BTreeMap<String, String> {
    sources
        .into_iter()
        .enumerate()
        .map(|(index, source)| (source.source_id.clone(), source_label(index)))
        .collect()
}

pub(super) fn invalid(message: &str) -> ReportError {
    ReportError::new("PERSONAL_REPORT_INVALID", message)
}

pub(super) fn too_large() -> ReportError {
    ReportError::new(
        "PERSONAL_REPORT_TOO_LARGE",
        "正文和依据附件合计超过该版本的发布字节上限",
    )
}

#[derive(Deserialize)]
pub(super) struct BlockContext<'a> {
    pub(super) text: &'a str,
    #[serde(default)]
    pub(super) ranges: Vec<SourceRange>,
}

pub(super) fn block_context(source: &ReportSource) -> Result<Vec<BlockContext<'_>>, ReportError> {
    let Some(value) = source.personal_context().filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let contexts =
        Vec::<BlockContext<'_>>::deserialize(value).map_err(|_| invalid("材料上下文格式无效"))?;
    if contexts
        .iter()
        .any(|c| c.text.trim().is_empty() || c.ranges.iter().any(|r| r.validate().is_err()))
    {
        return Err(invalid("材料上下文的原文或位置无效"));
    }
    Ok(contexts)
}
