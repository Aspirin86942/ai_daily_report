use crate::{scan::config::MAX_PARSED_FILE_CHARS, ReportError};
use daily_parsers::{
    contract::{ParseResult, PdfPageAudit, WorkerDiagnostic, MAX_AUDIT_BYTES},
    pdf_wire::PdfNegativeKind,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

// 缓存除出处外还包含解析状态和 PDF 页面元数据。
pub(super) const MAX_RECORD_BYTES: usize = MAX_AUDIT_BYTES + 2 * 1024 * 1024;
pub(super) const MAX_CONTENT_BYTES: usize = MAX_PARSED_FILE_CHARS as usize * char::MAX.len_utf8();
pub(super) const MAX_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;
pub(super) const MAX_BUSY_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheKey {
    pub file_id: String,
    pub source_guard: String,
    pub profile_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdfWindow {
    pub max_pages: u64,
    pub policy_version: String,
    pub extract_max_pages: u64,
    pub selected_pages: Option<Vec<u64>>,
}

impl PdfWindow {
    pub(in crate::scan) fn is_ocr_scan(&self) -> bool {
        self.selected_pages.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheQuery {
    pub key: CacheKey,
    pub pdf_window: Option<PdfWindow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdfObservation {
    pub page_count: u64,
    pub pages: PdfPageAudit,
}

impl PdfObservation {
    pub(in crate::scan) fn has_text(&self) -> bool {
        let observed = self.pages.observations.as_deref().unwrap_or_default();
        observed.last().is_some_and(|page| page.has_text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfNegative {
    NoText(PdfObservation),
    Damaged(WorkerDiagnostic),
    PasswordProtected(WorkerDiagnostic),
}

impl PdfNegative {
    pub(in crate::scan) fn kind(&self) -> PdfNegativeKind {
        match self {
            Self::NoText(_) => PdfNegativeKind::NoText,
            Self::Damaged(_) => PdfNegativeKind::InvalidPdf,
            Self::PasswordProtected(_) => PdfNegativeKind::Protected,
        }
    }
}

pub struct CachedParse {
    pub query: CacheQuery,
    pub result: ParseResult,
    pub source_sha256: String,
    pub pdf_observation: Option<PdfObservation>,
}

pub struct CachedNegative {
    pub query: CacheQuery,
    pub evidence: PdfNegative,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "key", rename_all = "snake_case")]
pub enum CacheReference {
    Parse(CacheKey),
    Negative(CacheKey),
}

impl CacheReference {
    pub(super) fn is_parse(&self) -> bool {
        matches!(self, Self::Parse(_))
    }

    pub(super) fn key(&self) -> &CacheKey {
        match self {
            Self::Parse(key) | Self::Negative(key) => key,
        }
    }
}

#[derive(Clone)]
pub struct CacheSnapshot {
    pub key: String,
    pub manifest: Vec<u8>,
    pub references: Vec<CacheReference>,
}

pub(in crate::scan) struct StoredSnapshot {
    pub origin: u64,
    pub manifest: Vec<u8>,
    pub(super) references: Vec<BoundReference>,
    pub(super) access_day: i64,
}

pub(super) struct Hit {
    pub(super) record_sha256: String,
    pub(super) last_access_day: i64,
    pub(super) parsed: bool,
    pub(super) value: Option<CacheValue>,
}

pub(in crate::scan) enum CacheValue {
    Parsed(ParseValue),
    Negative(PdfNegative),
}

pub(in crate::scan) struct ParseValue {
    pub result: Box<ParseResult>,
    pub source_sha256: String,
    pub observation: Option<PdfObservation>,
}

#[derive(Default)]
pub struct CacheHits {
    pub(super) entries: HashMap<CacheKey, Hit>,
    pub(super) session: Option<Arc<()>>,
}

impl CacheHits {
    pub(in crate::scan) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(in crate::scan) fn get(&self, key: &CacheKey) -> Option<&CacheValue> {
        self.entries.get(key)?.value.as_ref()
    }

    pub(in crate::scan) fn into_used(mut self) -> Self {
        self.entries.retain(|_, hit| hit.value.is_none());
        self
    }

    pub(in crate::scan) fn discard(&mut self, key: &CacheKey) {
        self.entries.remove(key);
    }

    pub(in crate::scan) fn retain_parse(
        &mut self,
        key: &CacheKey,
        accepts: impl FnOnce(&ParseResult) -> bool,
    ) {
        if matches!(self.get(key), Some(CacheValue::Parsed(hit)) if !accepts(&hit.result)) {
            self.entries.remove(key);
        }
    }

    pub(in crate::scan) fn take_for_scan(&mut self, query: &CacheQuery) -> Option<CacheValue> {
        let value = self.entries.get_mut(&query.key)?.value.take()?;
        let window = query.pdf_window.as_ref();
        if window.is_some_and(PdfWindow::is_ocr_scan) {
            let observed = match &value {
                CacheValue::Parsed(parsed) => parsed.observation.as_ref(),
                CacheValue::Negative(_) => None,
            };
            if observed.is_none_or(PdfObservation::has_text) {
                self.entries.remove(&query.key);
                return None;
            }
        }
        Some(value)
    }

    pub(super) fn proof(&self, reference: &CacheReference) -> Option<&Hit> {
        self.entries
            .get(reference.key())
            .filter(|hit| hit.parsed == reference.is_parse())
    }

    pub fn extend(&mut self, other: Self) {
        match (&self.session, &other.session) {
            (None, _) => {
                *self = other;
                return;
            }
            (Some(left), Some(right)) if !Arc::ptr_eq(left, right) => {
                self.session = Some(Arc::new(()));
            }
            _ => {}
        }
        self.entries.extend(other.entries);
    }
}

#[derive(Default)]
pub struct CacheBatch {
    pub hits: CacheHits,
    pub parsed: Vec<CachedParse>,
    pub negatives: Vec<CachedNegative>,
    pub snapshot: Option<CacheSnapshot>,
}

pub(super) struct ParseColumns {
    pub(super) backend: &'static str,
    pub(super) content_text: String,
    pub(super) content_sha256: String,
    pub(super) source_sha256: String,
}

pub(super) struct EncodedEntry {
    pub(super) key: CacheKey,
    pub(super) payload: Vec<u8>,
    pub(super) record_sha256: String,
    pub(super) parse: Option<ParseColumns>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BoundReference {
    pub(super) reference: CacheReference,
    pub(super) record_sha256: String,
}

#[derive(Default)]
pub(super) struct PreparedBatch {
    pub(super) hits: CacheHits,
    pub(super) entries: Vec<EncodedEntry>,
    pub(super) snapshot: Option<EncodedSnapshot>,
}

pub(super) struct EncodedSnapshot {
    pub(super) key: String,
    pub(super) manifest: Vec<u8>,
    pub(super) refs: String,
    pub(super) fingerprint: String,
}

pub(super) fn check_time(deadline: Instant) -> Result<(), ReportError> {
    if Instant::now() >= deadline {
        Err(ReportError::new(
            "SCAN_CACHE_DEADLINE",
            "扫描缓存收尾已到截止时间",
        ))
    } else {
        Ok(())
    }
}

pub(super) fn invalid(message: &'static str) -> ReportError {
    ReportError::new("SCAN_CACHE_INVALID", message)
}
