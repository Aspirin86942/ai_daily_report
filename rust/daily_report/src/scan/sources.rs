pub(crate) use super::allocation::{range_spans, ranges_for, AllocatedExcerpt, ExcerptBlock};
use super::{
    allocation::{range_gaps, ExcerptInput},
    config::{char_budget, MAX_PARSED_FILE_CHARS},
    parse::{self, Candidate, Completed, Outcome},
    reason,
};
use crate::{
    infra::json::digest,
    types::{file_source_id, USABLE_EXCERPT},
};
use chrono::{DateTime, Utc};
use daily_parsers::{
    contract::{
        ClassifyStatus, ContentUnit, ParsedContentAudit, ParserBackend, SourceGuardKind,
        SourceRange, SourceRangeUnit, WorkerDiagnostic, WorkerLane,
    },
    pdf_wire::PdfNegativeKind,
    settings::{
        Diagnostic, DiagnosticStage, ErrorCode, NormalizedScannerSettings, ParseStatus,
        PdfPageAudit, OCR_BACKEND,
    },
    PARSER_CONTENT_IDENTITY,
};
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct SourceProfile {
    pub observed_at_utc: String,
    limits: Value,
}

impl SourceProfile {
    pub(super) fn new(profile: &NormalizedScannerSettings, observed: DateTime<Utc>) -> Self {
        let mut limits = serde_json::to_value(&profile.parse).expect("serializable parse profile");
        limits["scan_admission"] = json!({
            "candidate_limit": profile.max_candidate_files,
            "file_char_limit": MAX_PARSED_FILE_CHARS,
            "total_char_limit": char_budget(profile),
            "pdf_inspection_page_limit": profile.max_total_pdf_classification_pages,
            "pdf_extraction_limit": profile.max_pdf_text_extractions,
        });
        limits["evidence_audit"] = json!({
            "version": 1,
            "algorithm_versions": {
                "cache_payload": "4",
                "excerpt": profile.parse.excerpt_policy_version,
                "admission": profile.admission_policy_version,
                "pdf_selection": profile.parse.pdf.selection_policy_version,
                "parser_content_identity": PARSER_CONTENT_IDENTITY,
            },
        });
        Self {
            observed_at_utc: observed.to_rfc3339(),
            limits,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScannedFile {
    pub relative_path: String,
    pub parse_status: ParseStatus,
    pub parser_backend: &'static str,
    pub worker_lane: &'static str,
    pub parse_truncated: bool,
    pub pdf_charged_pages: Option<u64>,
    pdf_page_audit: Option<PdfPageAudit>,
    pub pdf_error_code: Option<ErrorCode>,
    pub(crate) excerpt: AllocatedExcerpt,
    pub source_id: String,
    pub extension: String,
    pub size_bytes: u64,
    pub modified_at_utc: String,
    pub raw_sha256: Option<String>,
    pub excerpt_sha256: String,
    pub reason: Option<&'static str>,
    pub max_file_size_bytes: Option<u64>,
    pub ocr_tag: Option<String>,
    pub unverified: bool,
    pub priority: u64,
    pub pdf_extraction_slot: Option<bool>,
    pdf_ocr_reserved_pages: Option<u64>,
}

pub struct ScanExcerpt<'a> {
    pub text: &'a str,
    pub chars: usize,
    pub truncated: bool,
    pub audit: Option<&'a ParsedContentAudit>,
    pub units: Option<&'a [ContentUnit]>,
    pub read_ranges: Option<&'a [SourceRange]>,
    pub omitted_ranges: &'a [SourceRange],
    pub ranges: Option<&'a [SourceRange]>,
}

#[derive(Debug, Clone)]
pub struct PdfRuntime {
    pub status: ClassifyStatus,
    pub examined_pages: Option<u64>,
    pub page_count: Option<u64>,
    pub reused: bool,
    pub attempted: bool,
    pub requests: u64,
    pub native_document_opens: u64,
    pub native_page_reads: u64,
}

#[derive(Debug, Clone)]
pub struct ScanBenchFile {
    pub input_chars: u64,
    pub content_sha256: String,
    pub parse_duration_ms: u64,
    pub diagnostic_code: Option<String>,
    pub final_diagnostic: Option<Diagnostic>,
    pub source_guard_kind: Option<SourceGuardKind>,
    pub parse_attempted: bool,
    pub pdf_runtime: Option<PdfRuntime>,
}

// 每个文件只在组装时借用一次原生结果和最终结果。分类与页数属于原生阶段，
// 最终状态、诊断和耗时来自实际选中的结果。两次查询分别参与命中统计。
pub(super) struct FileObservation<'a> {
    file: &'a Candidate,
    native: &'a Completed,
    completed: &'a Completed,
    status: ParseStatus,
    failed: bool,
    pub parse_attempted: bool,
    pub classify_attempted: bool,
    pub cache_hits: u64,
    pub diagnostic: Option<Diagnostic>,
}

impl<'a> FileObservation<'a> {
    pub fn new(file: &'a Candidate) -> Self {
        let native = file.completed.as_ref().expect("native scan completed");
        let completed = file.result();
        let status = completed.outcome.status();
        let failed = matches!(status, ParseStatus::Error | ParseStatus::Timeout);
        let parse_attempted = completed.attempted
            && (file.ocr.is_some()
                || completed.pdf.as_ref().is_none_or(|pdf| {
                    pdf.extraction_slot
                        && pdf.classification.status == ClassifyStatus::TextInParseWindow
                }));
        Self {
            file,
            native,
            completed,
            status,
            failed,
            parse_attempted,
            classify_attempted: native.pdf.is_some() && native.attempted,
            cache_hits: file.results().filter(|result| result.reused).count() as u64,
            diagnostic: completed.diagnostic().filter(|_| failed).map(diagnostic),
        }
    }

    pub fn benchmark(&self, input: &ExcerptInput<'_>) -> ScanBenchFile {
        let completed = self.completed;
        let ocr_pdf = self
            .file
            .ocr
            .as_ref()
            .and_then(|complete| complete.pdf.as_ref());
        ScanBenchFile {
            input_chars: input.content_chars as u64,
            content_sha256: digest(input.content.as_bytes()),
            parse_duration_ms: if self.parse_attempted
                && self.status != ParseStatus::NotParsed
                && !(completed.reused && completed.obtained().is_some())
            {
                completed.duration_ms
            } else {
                0
            },
            diagnostic_code: completed.diagnostic().map(|error| error.error_code.clone()),
            final_diagnostic: self.diagnostic.clone(),
            source_guard_kind: self.file.guard.as_ref().map(|guard| guard.kind),
            parse_attempted: self.parse_attempted,
            pdf_runtime: self.native.pdf.as_ref().map(|pdf| PdfRuntime {
                status: pdf.classification.status,
                examined_pages: pdf.classification.result_examined_pages,
                page_count: pdf.classification.page_count,
                reused: self.native.reused,
                attempted: self.native.attempted,
                requests: pdf.requests + ocr_pdf.map_or(0, |ocr| ocr.requests),
                native_document_opens: pdf.document_opens
                    + ocr_pdf.map_or(0, |ocr| ocr.document_opens),
                native_page_reads: pdf.page_reads + ocr_pdf.map_or(0, |ocr| ocr.page_reads),
            }),
        }
    }

    pub fn source(
        &self,
        mut excerpt: AllocatedExcerpt,
        profile: &NormalizedScannerSettings,
    ) -> ScannedFile {
        let file = self.file;
        let completed = self.completed;
        let parsed = completed.obtained();
        let worker_diagnostic = completed.diagnostic();
        let no_text = matches!(
            completed.outcome,
            Outcome::Negative(PdfNegativeKind::NoText)
        );
        let pdf = self.native.pdf.as_ref();
        let classification = pdf.map(|pdf| &pdf.classification);
        let pdf_page_audit = classification.and_then(|result| result.page_audit.as_ref());
        if let Some(page_count) = classification.and_then(|result| result.page_count) {
            let mut read = range_spans(
                excerpt.read_ranges.as_deref().unwrap_or_default(),
                SourceRangeUnit::PdfPage,
            );
            if let Some(pages) = pdf_page_audit.filter(|_| no_text) {
                read.extend(pages.checked_pages.iter().map(|&page| (page, page + 1)));
            }
            read.sort_unstable();
            range_gaps(
                1,
                page_count + 1,
                SourceRangeUnit::PdfPage,
                "unread",
                read,
                &mut excerpt.omitted_ranges,
            );
        }
        let parse_truncated = parsed.is_some_and(|(result, _)| result.truncated)
            || (no_text
                && classification
                    .is_some_and(|result| result.page_count > result.result_examined_pages));
        let detected = worker_diagnostic.and_then(|diagnostic| {
            file.office_routes
                .iter()
                .find(|route| Some(route.backend.as_str()) == diagnostic.backend.as_deref())
        });
        let (parser_backend, worker_lane) =
            if file.ocr.is_some() && (parsed.is_some() || self.parse_attempted) {
                (OCR_BACKEND, WorkerLane::RustPdfProcessV3.as_str())
            } else if no_text {
                ("pdf_metadata_v2", WorkerLane::RustCore.as_str())
            } else if let Some((result, _)) = parsed {
                (result.parser_backend.as_str(), result.worker_lane.as_str())
            } else if self.parse_attempted && self.failed {
                let backend = detected
                    .map(|route| route.backend)
                    .or(file.backend)
                    .expect("attempted file has a backend");
                (backend.as_str(), backend.lane().as_str())
            } else {
                ("not_parsed", "not_parsed")
            };
        let reason = completed
            .outcome
            .reason()
            .or_else(|| excerpt.truncated.then_some("excerpt_character_budget"))
            .or_else(|| {
                (self.status == ParseStatus::Success && excerpt.text.is_empty()).then_some(
                    if parser_backend == OCR_BACKEND {
                        "pdf_image_ocr_empty"
                    } else {
                        "empty_document"
                    },
                )
            });
        let modified = file
            .file
            .modified_utc()
            .expect("discovery produced a valid modification timestamp");
        ScannedFile {
            relative_path: file.relative_path.clone(),
            parse_status: self.status,
            parser_backend,
            worker_lane,
            parse_truncated,
            pdf_charged_pages: pdf.map(|pdf| pdf.charged_pages),
            pdf_page_audit: pdf_page_audit.cloned(),
            pdf_error_code: if file.file.extension == ".pdf" {
                self.diagnostic.as_ref().map(|error| error.error_code)
            } else {
                None
            },
            source_id: file_source_id(&file.relative_path),
            extension: file.file.extension.clone(),
            size_bytes: file.file.size_bytes,
            modified_at_utc: modified.to_rfc3339(),
            raw_sha256: parsed
                .filter(|_| !excerpt.text.is_empty())
                .map(|(_, hash)| hash.clone()),
            excerpt_sha256: digest(excerpt.text.as_bytes()),
            reason,
            max_file_size_bytes: (reason == Some(reason::FILE_SIZE_POLICY)).then(|| {
                detected
                    .map(|route| route.max_file_size_bytes)
                    .unwrap_or_else(|| parse::file_size_limit(profile, file.backend))
            }),
            ocr_tag: worker_diagnostic
                .filter(|d| d.message.starts_with("PDF_OCR_"))
                .map(|d| d.message.clone()),
            unverified: parser_backend == OCR_BACKEND && parsed.is_some(),
            priority: file.priority,
            pdf_extraction_slot: pdf.map(|pdf| pdf.extraction_slot),
            pdf_ocr_reserved_pages: file
                .ocr
                .as_ref()
                .and_then(|result| result.query.as_ref())
                .and_then(|query| query.pdf_window.as_ref())
                .map(|window| window.extract_max_pages),
            excerpt,
        }
    }
}

fn diagnostic(error: &WorkerDiagnostic) -> Diagnostic {
    let code = error.error_code.parse().unwrap_or(ErrorCode::ParserFailed);
    let backend = if !error.retryable
        && matches!(code, ErrorCode::ParserFailed | ErrorCode::PdfProtected)
        && error.backend.as_deref() == Some(ParserBackend::RustPdfiumV3.as_str())
        && error.message.contains("FPDF_ERR_")
    {
        Some("pdf_classifier".into())
    } else {
        error.backend.clone()
    };
    Diagnostic {
        error_code: code,
        stage: DiagnosticStage::Parse,
        message: error.message.chars().take(4096).collect(),
        retryable: error.retryable,
        file_path: error.file_path.clone(),
        backend,
    }
}

impl ScannedFile {
    pub fn pdf_pages(&self) -> Option<&PdfPageAudit> {
        self.pdf_page_audit.as_ref()
    }

    pub fn coverage_limits(&self, profile: &SourceProfile) -> Value {
        let mut limits = profile.limits.clone();
        let admission = &mut limits["scan_admission"];
        admission["priority"] = self.priority.into();
        admission["pdf_reserved_pages"] =
            json!(self.pdf_extraction_slot.and(self.pdf_charged_pages));
        admission["pdf_extraction_slot"] = json!(self.pdf_extraction_slot);
        if let Some(pages) = self.pdf_ocr_reserved_pages {
            admission["pdf_ocr_reserved_pages"] = pages.into();
        }
        let audit = &mut limits["evidence_audit"];
        if let Some(parser) = &self.excerpt.audit {
            audit["usable_chars"] = json!(parser.usable_chars);
            audit["encoding"] = json!(parser.encoding);
            audit["detected_format"] = json!(parser.detected_format);
        }
        audit["primary_status"] = match self.parse_status {
            ParseStatus::NotParsed => "not_parsed",
            ParseStatus::Timeout | ParseStatus::Error => "parse_failed",
            ParseStatus::Success if self.excerpt.text.is_empty() => "empty_excerpt",
            ParseStatus::Success => USABLE_EXCERPT,
        }
        .into();
        if self.unverified {
            audit["text_unverified"] = true.into();
        }
        if let Some(reason) = self.reason {
            audit["primary_reason"] = reason.into();
        }
        if let Some(limit) = self.max_file_size_bytes {
            audit["max_file_size_bytes"] = limit.into();
        }
        if let Some(pages) = self.pdf_pages() {
            audit["pdf_page_audit"] = json!(pages);
        }
        audit["parser_version"] = self.parser_backend.into();
        limits
    }

    pub(crate) fn report_limits(&self, profile: &SourceProfile, tags: impl Serialize) -> Value {
        let mut limits = self.coverage_limits(profile);
        limits["evidence_audit"]["secondary_tags"] = json!(tags);
        limits
    }

    pub fn benchmark_excerpt(&self) -> ScanExcerpt<'_> {
        ScanExcerpt {
            text: &self.excerpt.text,
            chars: self.excerpt.chars,
            truncated: self.excerpt.truncated,
            audit: self.excerpt.audit.as_ref(),
            units: self.excerpt.units.as_deref(),
            read_ranges: self.excerpt.read_ranges.as_deref(),
            omitted_ranges: &self.excerpt.omitted_ranges,
            ranges: self.excerpt.ranges.as_deref(),
        }
    }

    pub fn benchmark_blocks(&self) -> impl Iterator<Item = (usize, &[usize])> {
        self.excerpt
            .blocks
            .iter()
            .map(|block| (block.end, block.inherited.as_slice()))
    }
}

impl AllocatedExcerpt {
    pub(crate) fn write_file_ranges(&self, audit: &mut Value) {
        if self.audit.is_some() {
            audit["read_ranges"] = json!(self.read_ranges);
        }
        if !self.omitted_ranges.is_empty() {
            audit["omitted_ranges"] = json!(self.omitted_ranges);
        }
    }
}
