use super::{
    cache::{CacheKey, CacheQuery, PdfNegative, PdfObservation, PdfWindow},
    config::{exceeds_file_chars, DEFAULT_MAX_FILE_SIZE_BYTES, MAX_PARSED_FILE_CHARS},
    pdf::{PdfClient, PdfClientError},
    reason,
    source_guard::{observe, source_changed, source_sha256, Access, SourceGuard},
};
use crate::infra::json::digest;
use daily_parsers::{
    contract::{
        ClassifyResult, ClassifyStatus, ParseRequest, ParseResult, ParserBackend, ParserLimits,
        WorkerDiagnostic, WorkerLane, OCR_CHARS_PER_FILE, OCR_TIMEOUT_MS,
        OFFICE_CONTENT_MISSING_MESSAGE,
    },
    discovery::{ArchivedPathFilter, DiscoveredFileOut},
    office::{self, OfficeRoute},
    pdf_wire::{InspectAndExtract, PdfNegativeKind, PdfResponse, PdfSourceGuard},
    settings::{
        DiagnosticStage, ErrorCode, ExecutionProfile, NormalizedScannerSettings,
        OfficeParseProfile, ParseStatus,
    },
    text::{self, LightTextError},
    PARSER_CONTENT_IDENTITY,
};
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

const PARSE_POLICY: &str = "scan_v4";
pub(super) const PDF: ParserBackend = ParserBackend::RustPdfiumV3;

pub(super) struct Candidate {
    pub file: DiscoveredFileOut,
    pub relative_path: String,
    pub priority: u64,
    pub backend: Option<ParserBackend>,
    pub office_routes: Vec<OfficeRoute>,
    pub guard: Option<SourceGuard>,
    pub completed: Option<Completed>,
    pub ocr: Option<Box<Completed>>,
}

pub(super) fn extension_timeout(execution: &ExecutionProfile, extension: &str) -> u64 {
    execution
        .file_timeout_by_extension_ms
        .get(extension)
        .copied()
        .unwrap_or(execution.file_timeout_ms)
}

pub(crate) fn office_route(
    profile: &NormalizedScannerSettings,
    path: &Path,
    original: &str,
    actual: &str,
) -> Option<OfficeRoute> {
    OfficeRoutes::new(profile).route(path, original, actual)
}

pub(super) struct OfficeRoutes<'a> {
    profile: &'a NormalizedScannerSettings,
    filter: Option<ArchivedPathFilter>,
}

impl<'a> OfficeRoutes<'a> {
    pub fn new(profile: &'a NormalizedScannerSettings) -> Self {
        let rules = &profile.discovery;
        let filter =
            ArchivedPathFilter::new(&rules.allowed_extensions, &rules.ignored_patterns, &[]).ok();
        Self { profile, filter }
    }

    fn route(&self, path: &Path, original: &str, actual: &str) -> Option<OfficeRoute> {
        let detected = backend(actual, self.profile)?;
        let planned = backend(original, self.profile)?;
        if planned.lane() != WorkerLane::RustOfficeInProcess
            || detected.lane() != planned.lane()
            || !self
                .profile
                .discovery
                .allowed_extensions
                .iter()
                .any(|ext| ext == original)
        {
            return None;
        }
        let name = Path::new(path.file_name()?).with_extension(actual.strip_prefix('.')?);
        if !self.filter.as_ref()?.allows(&name, path.parent()?).ok()? {
            return None;
        }
        let execution = &self.profile.execution;
        Some(OfficeRoute {
            extension: actual.to_owned(),
            backend: detected,
            max_file_size_bytes: file_size_limit(self.profile, Some(planned))
                .min(file_size_limit(self.profile, Some(detected))),
            timeout_ms: extension_timeout(execution, original)
                .min(extension_timeout(execution, actual)),
        })
    }

    pub fn plan(&self, file: &mut Candidate) {
        let path = Path::new(&file.file.path);
        file.office_routes = self
            .profile
            .discovery
            .allowed_extensions
            .iter()
            .filter_map(|ext| self.route(path, &file.file.extension, ext))
            .collect();
    }
}

impl Candidate {
    fn office_route_for(&self, result: &ParseResult) -> Option<&OfficeRoute> {
        self.office_routes.iter().find(|route| {
            route.backend == result.parser_backend
                && route.extension.strip_prefix('.') == result.detected_format()
        })
    }

    fn timeout_ms(&self, execution: &ExecutionProfile, window: Option<&PdfWindow>) -> u64 {
        let timeout = extension_timeout(execution, &self.file.extension);
        match window {
            Some(window) if window.is_ocr_scan() => timeout.min(OCR_TIMEOUT_MS),
            _ => timeout,
        }
    }

    pub fn accepts(&self, result: &ParseResult) -> bool {
        if result.file_type != self.file.extension || !result.matches_route() {
            return false;
        }
        if result.worker_lane != WorkerLane::RustOfficeInProcess {
            return self.backend == Some(result.parser_backend);
        }
        self.office_route_for(result)
            .is_some_and(|route| self.file.size_bytes <= route.max_file_size_bytes)
    }

    pub fn result(&self) -> &Completed {
        self.ocr
            .as_deref()
            .or(self.completed.as_ref())
            .expect("completed scan")
    }

    pub fn results(&self) -> impl Iterator<Item = &Completed> {
        self.completed.iter().chain(self.ocr.as_deref())
    }
}

pub(super) struct Completed {
    pub outcome: Outcome,
    pub query: Option<CacheQuery>,
    pub reused: bool,
    pub attempted: bool,
    pub duration_ms: u64,
    pub pdf: Option<Box<PdfScan>>,
}

pub(super) enum Outcome {
    Parsed {
        result: Box<ParseResult>,
        source_sha256: String,
        inspection_only: bool,
    },
    Negative(PdfNegativeKind),
    Omitted(&'static str),
    Failed {
        reason: &'static str,
        status: ParseStatus,
        diagnostic: WorkerDiagnostic,
    },
}

impl Completed {
    pub fn new(outcome: Outcome) -> Self {
        Self {
            outcome,
            query: None,
            reused: false,
            attempted: false,
            duration_ms: 0,
            pdf: None,
        }
    }

    pub fn diagnostic(&self) -> Option<&WorkerDiagnostic> {
        match &self.outcome {
            Outcome::Failed { diagnostic, .. } => Some(diagnostic),
            Outcome::Negative(_) => self.pdf.as_ref()?.classification.diagnostic.as_ref(),
            _ => None,
        }
    }

    pub fn obtained(&self) -> Option<(&ParseResult, &String)> {
        match &self.outcome {
            Outcome::Parsed {
                result,
                source_sha256,
                inspection_only: false,
            } => Some((result, source_sha256)),
            _ => None,
        }
    }
}

impl Outcome {
    fn content(result: ParseResult, inspection_only: bool) -> Self {
        Self::Parsed {
            result: Box::new(result),
            source_sha256: String::new(),
            inspection_only,
        }
    }

    pub fn status(&self) -> ParseStatus {
        match self {
            Self::Parsed {
                inspection_only: false,
                ..
            }
            | Self::Negative(PdfNegativeKind::NoText) => ParseStatus::Success,
            Self::Omitted(_)
            | Self::Parsed {
                inspection_only: true,
                ..
            } => ParseStatus::NotParsed,
            Self::Failed { status, .. } => *status,
            Self::Negative(_) => ParseStatus::Error,
        }
    }

    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Parsed {
                inspection_only, ..
            } => inspection_only.then_some(reason::PDF_EXTRACTION_LIMIT),
            Self::Negative(PdfNegativeKind::NoText) => Some("pdf_window_no_text"),
            Self::Negative(PdfNegativeKind::InvalidPdf) => Some("pdf_damaged"),
            Self::Negative(PdfNegativeKind::Protected) => Some(reason::PDF_PROTECTED),
            Self::Omitted(reason) | Self::Failed { reason, .. } => Some(reason),
        }
    }
}

pub(super) struct PdfScan {
    pub classification: ClassifyResult,
    pub charged_pages: u64,
    pub extraction_slot: bool,
    pub requests: u64,
    pub document_opens: u64,
    pub page_reads: u64,
}

impl PdfScan {
    pub fn into_observation(self) -> Option<PdfObservation> {
        Some(PdfObservation {
            page_count: self.classification.page_count?,
            pages: self.classification.page_audit?,
        })
    }

    pub fn into_negative(self, kind: PdfNegativeKind) -> Option<PdfNegative> {
        Some(match kind {
            PdfNegativeKind::NoText => PdfNegative::NoText(self.into_observation()?),
            PdfNegativeKind::InvalidPdf => PdfNegative::Damaged(self.classification.diagnostic?),
            PdfNegativeKind::Protected => {
                PdfNegative::PasswordProtected(self.classification.diagnostic?)
            }
        })
    }
}

pub(super) fn backend(
    extension: &str,
    profile: &NormalizedScannerSettings,
) -> Option<ParserBackend> {
    ParserBackend::for_extension(extension, profile.parse.office.legacy_extensions_enabled)
}

pub(super) fn query(
    file: &Candidate,
    backend: ParserBackend,
    profile: &NormalizedScannerSettings,
    pdf_pages: u64,
    pdf_identity: Option<&str>,
) -> CacheQuery {
    let pdf_window = (backend == PDF).then(|| PdfWindow {
        max_pages: pdf_pages,
        policy_version: profile.parse.pdf.selection_policy_version.clone(),
        extract_max_pages: pdf_pages,
        selected_pages: None,
    });
    query_for_window(file, backend, profile, pdf_window, pdf_identity)
}

pub(super) fn query_for_window(
    file: &Candidate,
    backend: ParserBackend,
    profile: &NormalizedScannerSettings,
    pdf_window: Option<PdfWindow>,
    pdf_identity: Option<&str>,
) -> CacheQuery {
    let route = (
        PARSE_POLICY,
        PARSER_CONTENT_IDENTITY,
        &file.file.extension,
        file_size_limit(profile, Some(backend)),
        backend,
        file.timeout_ms(&profile.execution, pdf_window.as_ref()),
    );
    let fingerprint = if backend == ParserBackend::LightTextV2 {
        serde_json::to_vec(&(route, text_profile(profile)))
    } else if let Some(window) = &pdf_window {
        serde_json::to_vec(&(
            route,
            pdf_limits(profile, window),
            window,
            profile.pdf_classification_timeout_ms,
            pdf_identity,
        ))
    } else {
        serde_json::to_vec(&(route, office_profile(profile), &file.office_routes))
    }
    .expect("parse profile is serializable");
    CacheQuery {
        key: CacheKey {
            file_id: file.file.file_identity.clone(),
            source_guard: file
                .guard
                .as_ref()
                .expect("admitted source has a guard")
                .sha256
                .clone(),
            profile_hash: digest(&fingerprint),
        },
        pdf_window,
    }
}

pub(super) fn inspection_query(query: &CacheQuery) -> CacheQuery {
    let mut query = query.clone();
    query.key.profile_hash = digest(format!("inspection/{}", query.key.profile_hash).as_bytes());
    query
}

fn text_profile(profile: &NormalizedScannerSettings) -> daily_parsers::settings::TextParseProfile {
    let mut text = profile.parse.text.clone();
    text.max_chars = text.max_chars.min(MAX_PARSED_FILE_CHARS);
    text.excerpt_max_chars = text.excerpt_max_chars.min(MAX_PARSED_FILE_CHARS);
    text
}

pub(super) fn file_size_limit(
    profile: &NormalizedScannerSettings,
    backend: Option<ParserBackend>,
) -> u64 {
    let configured = profile.execution.max_file_size_bytes;
    if backend == Some(ParserBackend::RustXlsxBoundedV2) {
        // 单独配置工作簿上限，避免调高普通文件额度时反而缩小工作簿范围。
        // 旧配置仍按原来的默认值特例处理，显式的小文件限制继续生效。
        if let Some(limit) = profile.execution.xlsx_max_file_size_bytes {
            return limit.min(office::MAX_XLSX_FILE_BYTES);
        }
        if configured == DEFAULT_MAX_FILE_SIZE_BYTES {
            office::MAX_XLSX_FILE_BYTES
        } else {
            configured.min(office::MAX_XLSX_FILE_BYTES)
        }
    } else {
        configured
    }
}

pub(super) fn ocr_char_limit(profile: &NormalizedScannerSettings) -> u64 {
    profile.parse.pdf.excerpt_max_chars.min(OCR_CHARS_PER_FILE)
}

fn pdf_limits(profile: &NormalizedScannerSettings, window: &PdfWindow) -> ParserLimits {
    if let Some(selected_pages) = &window.selected_pages {
        ParserLimits::PdfImageOcr {
            max_pages: window.extract_max_pages,
            excerpt_max_chars: ocr_char_limit(profile),
            selected_pages: selected_pages.clone(),
        }
    } else {
        ParserLimits::Pdf {
            max_pages: window.extract_max_pages,
            excerpt_max_chars: profile
                .parse
                .pdf
                .excerpt_max_chars
                .min(MAX_PARSED_FILE_CHARS),
            selected_pages: None,
        }
    }
}

fn office_profile(profile: &NormalizedScannerSettings) -> OfficeParseProfile {
    let mut office = profile.parse.office.clone();
    office.document_excerpt_max_chars =
        office.document_excerpt_max_chars.min(MAX_PARSED_FILE_CHARS);
    office
}

pub(super) fn run(
    file: &Candidate,
    query: &CacheQuery,
    root: &Path,
    profile: &NormalizedScannerSettings,
    dispatch_deadline: Instant,
    pdf: Option<(&mut PdfClient, bool)>,
) -> Completed {
    let started = Instant::now();
    let backend = file.backend.expect("admitted file has a parser");
    let timeout_ms = file.timeout_ms(&profile.execution, query.pdf_window.as_ref());
    let mut deadline = dispatch_deadline.min(started + Duration::from_millis(timeout_ms));
    let guard = file.guard.as_ref().expect("admitted source has a guard");
    if let Err(error) = verify_source(file, root, deadline, Access::Metadata) {
        return Completed::new(source_error(file, &error));
    }
    let mut pdf_scan = None;
    let mut outcome = if let Some((client, extract)) = pdf {
        let window = query.pdf_window.as_ref().expect("PDF has a page window");
        let parse_request = request(
            file,
            backend,
            profile,
            pdf_limits(profile, window),
            deadline,
        );
        let (result, evidence) = parse_pdf(
            file,
            client,
            window,
            parse_request,
            extract,
            deadline,
            profile.pdf_classification_timeout_ms,
        );
        let Some(evidence) = evidence else {
            return Completed::new(result);
        };
        pdf_scan = Some(Box::new(evidence));
        result
    } else if backend == ParserBackend::LightTextV2 {
        let profile_text = text_profile(profile);
        match text::parse_light_text_until(
            Path::new(&file.file.path),
            &file.file.extension,
            &profile_text,
            profile.execution.max_file_size_bytes,
            deadline,
        ) {
            Ok(parsed) => Outcome::content(
                ParseResult {
                    file_path: file.file.path.clone(),
                    file_type: file.file.extension.clone(),
                    content: parsed.content,
                    evidence_audit: Some(parsed.evidence_audit),
                    parser_backend: backend,
                    worker_lane: backend.lane(),
                    truncated: parsed.truncated,
                    duration_ms: elapsed_ms(started),
                    observed_source_version: file.file.source_version.clone(),
                },
                false,
            ),
            Err(error) => failed(
                file,
                match error {
                    LightTextError::FileTooLarge => ErrorCode::FileTooLarge,
                    LightTextError::TimedOut => ErrorCode::ParserTimeout,
                    _ => ErrorCode::ParserFailed,
                },
                error.to_string(),
                true,
            ),
        }
    } else {
        let request = request(file, backend, profile, office_profile(profile), deadline);
        match office::parse_with_routes(&request, Some((started, &file.office_routes))) {
            Ok(result) => {
                if let Some(route) = file.office_route_for(&result) {
                    deadline = deadline.min(started + Duration::from_millis(route.timeout_ms));
                }
                Outcome::content(result, false)
            }
            Err(diagnostic) => classify_error(*diagnostic),
        }
    };
    if let Outcome::Parsed {
        result,
        inspection_only,
        ..
    } = outcome
    {
        outcome = parsed_outcome(file, result, guard, root, deadline, inspection_only);
    }
    if let Some(error) = verify_source(file, root, deadline, Access::Metadata)
        .err()
        .filter(|error| {
            error.kind() != io::ErrorKind::TimedOut || outcome.status() != ParseStatus::Timeout
        })
    {
        outcome = source_error(file, &error);
        if let Some(pdf) = pdf_scan.as_mut() {
            // A verified preflight does not attest to observations from a changed source.
            pdf.classification = unknown();
        }
    }
    Completed {
        outcome,
        query: Some(query.clone()),
        reused: false,
        attempted: true,
        duration_ms: elapsed_ms(started),
        pdf: pdf_scan,
    }
}

fn request<L>(
    file: &Candidate,
    backend: ParserBackend,
    profile: &NormalizedScannerSettings,
    parser_limits: L,
    deadline: Instant,
) -> ParseRequest<L> {
    ParseRequest {
        file_path: file.file.path.clone(),
        file_type: file.file.extension.clone(),
        backend,
        remaining_timeout_ms: (deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64)
            .max(1),
        max_file_size_bytes: file_size_limit(profile, Some(backend)),
        parser_limits,
        expected_source_version: file.file.source_version.clone(),
    }
}

fn parse_pdf(
    file: &Candidate,
    client: &mut PdfClient,
    window: &PdfWindow,
    parse: ParseRequest,
    extract: bool,
    deadline: Instant,
    inspect_timeout_ms: u64,
) -> (Outcome, Option<PdfScan>) {
    let guard = file.guard.as_ref().expect("PDF source has a guard");
    let mut wire = InspectAndExtract::new(
        parse,
        window.max_pages,
        window.policy_version.clone(),
        extract,
    );
    wire.expected_source_guard = Some(PdfSourceGuard {
        kind: guard.kind,
        sha256: guard.sha256.clone(),
    });
    wire.inspect_timeout_ms = Some(inspect_timeout_ms);
    let before = client.business_requests_sent();
    let mut submitted = false;
    let response = client.inspect_and_extract(&wire, deadline, &mut submitted);
    let requests = client.business_requests_sent().saturating_sub(before);
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            let code = match error {
                PdfClientError::Timeout => ErrorCode::ParserTimeout,
                PdfClientError::Start(_) | PdfClientError::PdfiumUnavailable(_) => {
                    ErrorCode::ParserStartFailed
                }
                PdfClientError::Protocol(_) | PdfClientError::InvalidRequest(_) => {
                    ErrorCode::ParserInvalidPayload
                }
                PdfClientError::WorkerExited => ErrorCode::ParserFailed,
            };
            let outcome = failed(file, code, error.to_string(), true);
            return (
                outcome,
                submitted.then(|| PdfScan {
                    classification: unknown(),
                    charged_pages: window.max_pages,
                    extraction_slot: false,
                    requests,
                    document_opens: 0,
                    page_reads: 0,
                }),
            );
        }
    };
    let (outcome, scan) = interpret_pdf_response(file, wire, response, requests);
    (outcome, Some(scan))
}

/// 客户端已经校验协议和请求身份。这里仅把返回内容转换为扫描结果和配额记录。
pub(super) fn interpret_pdf_response(
    file: &Candidate,
    wire: InspectAndExtract,
    response: PdfResponse,
    requests: u64,
) -> (Outcome, PdfScan) {
    let extract = wire.extract;
    let negative = response.negative_kind();
    let scan = PdfScan {
        extraction_slot: extract
            && response.classification.status == ClassifyStatus::TextInParseWindow,
        classification: response.classification,
        charged_pages: wire.inspect_max_pages,
        requests,
        document_opens: u64::from(response.native_document_opens),
        page_reads: response.native_page_reads,
    };
    let diagnostic = || {
        scan.classification.diagnostic.clone().unwrap_or_else(|| {
            diagnostic(
                file,
                ErrorCode::ParserInvalidPayload,
                "PDF response has no definitive result".into(),
                true,
            )
        })
    };
    let body = |result| Outcome::content(result, !extract);
    // 只有原生检查会产生负缓存或只检查未提取的结果。两种提取共用响应与错误解释。
    let outcome = match (wire.ocr_pages(), negative) {
        (None, Some(kind)) => Outcome::Negative(kind),
        (None, None) if scan.classification.status != ClassifyStatus::TextInParseWindow => {
            classify_error(diagnostic())
        }
        (None, None) if !extract => body(ParseResult {
            file_path: file.file.path.clone(),
            file_type: file.file.extension.clone(),
            content: String::new(),
            evidence_audit: Some(Default::default()),
            parser_backend: PDF,
            worker_lane: PDF.lane(),
            truncated: false,
            duration_ms: 0,
            observed_source_version: wire.parse.expected_source_version,
        }),
        _ => match response.extraction {
            Some(Ok(result)) => body(result),
            Some(Err(error)) => classify_error(error),
            None => classify_error(diagnostic()),
        },
    };
    (outcome, scan)
}

pub(super) fn verify_source(
    file: &Candidate,
    root: &Path,
    deadline: Instant,
    access: Access,
) -> io::Result<()> {
    if file.guard.as_ref() == Some(&observe(&file.file, root, deadline, access)?) {
        Ok(())
    } else {
        Err(source_changed())
    }
}

fn parsed_outcome(
    file: &Candidate,
    mut result: Box<ParseResult>,
    guard: &SourceGuard,
    root: &Path,
    deadline: Instant,
    inspection_only: bool,
) -> Outcome {
    if !file.accepts(&result)
        || result.file_path != file.file.path
        || result.observed_source_version != file.file.source_version
        || exceeds_file_chars(&result.content)
        || result
            .evidence_audit
            .as_ref()
            .is_some_and(|audit| audit.validate(&result.content).is_err())
    {
        return failed(
            file,
            ErrorCode::ParserInvalidPayload,
            "parser result does not match the source request".into(),
            true,
        );
    }
    match source_sha256(&file.file, guard, root, deadline) {
        Ok(source_sha256) => {
            result.observed_source_version.clone_from(&guard.sha256);
            Outcome::Parsed {
                result,
                source_sha256,
                inspection_only,
            }
        }
        Err(error) => source_error(file, &error),
    }
}

pub(super) fn source_error(file: &Candidate, error: &io::Error) -> Outcome {
    let code = match error.kind() {
        io::ErrorKind::TimedOut => ErrorCode::StageDeadlineExhausted,
        io::ErrorKind::InvalidData => ErrorCode::SourceVersionChanged,
        _ => ErrorCode::SourceGuardUnavailable,
    };
    failed(file, code, error.to_string(), true)
}

pub(super) fn failed(
    file: &Candidate,
    code: ErrorCode,
    message: String,
    retryable: bool,
) -> Outcome {
    classify_error(diagnostic(file, code, message, retryable))
}

fn diagnostic(
    file: &Candidate,
    code: ErrorCode,
    message: String,
    retryable: bool,
) -> WorkerDiagnostic {
    WorkerDiagnostic {
        error_code: code.as_str().into(),
        message,
        retryable,
        stage: DiagnosticStage::Parse.as_str().into(),
        file_path: Some(file.file.path.clone()),
        backend: file.backend.map(|backend| backend.as_str().into()),
    }
}

fn classify_error(diagnostic: WorkerDiagnostic) -> Outcome {
    let (reason, status) = match diagnostic.error_code.parse() {
        Ok(ErrorCode::ParserTimeout) => ("parser_timeout", ParseStatus::Timeout),
        Ok(ErrorCode::StageDeadlineExhausted) => ("scan_deadline", ParseStatus::Timeout),
        Ok(ErrorCode::SourceVersionChanged) => ("source_version_changed", ParseStatus::Error),
        Ok(ErrorCode::SourceGuardUnavailable) => ("source_guard_unavailable", ParseStatus::Error),
        Ok(ErrorCode::ParserStartFailed) => ("parser_start_failed", ParseStatus::Error),
        Ok(ErrorCode::ProfileRouteInvariant) => ("profile_route_invariant", ParseStatus::Error),
        Ok(ErrorCode::PdfProtected) => (reason::PDF_PROTECTED, ParseStatus::Error),
        Ok(ErrorCode::FileTooLarge) => (reason::FILE_SIZE_POLICY, ParseStatus::NotParsed),
        _ if diagnostic.message == OFFICE_CONTENT_MISSING_MESSAGE => {
            (reason::OFFICE_CONTENT_MISSING, ParseStatus::Error)
        }
        _ => ("parse_failed", ParseStatus::Error),
    };
    Outcome::Failed {
        diagnostic,
        reason,
        status,
    }
}

fn unknown() -> ClassifyResult {
    ClassifyResult {
        status: ClassifyStatus::Unknown,
        page_count: None,
        result_examined_pages: None,
        page_audit: None,
        diagnostic: None,
    }
}

pub(super) fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}
