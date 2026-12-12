mod captions;
mod charts;
mod common;
mod compound;
mod documents;
mod legacy;
mod ooxml;
mod parts;
mod spreadsheet;
mod xlsx;

use crate::contract::{ParseRequest, ParseResult, ParserBackend, WorkerDiagnostic};
use crate::discovery::source_version_from_metadata;
use crate::settings::{DiagnosticStage, ErrorCode, OfficeParseProfile};
use common::{
    check_time, OfficeContent, OfficeInput, ParseFailure, INVALID_OFFICE, READ_FAILED,
    SOURCE_CHANGED, TIMED_OUT, TOO_LARGE,
};
use parts::{CheckedReader, PartBudget};
use std::fs::{self, File};
use std::io::{Read, Seek};
use std::path::Path;
use std::time::{Duration, Instant};

pub const MAX_XLSX_FILE_BYTES: u64 = 200 * 1024 * 1024;

#[derive(serde::Serialize)]
pub struct OfficeRoute {
    pub extension: String,
    pub backend: ParserBackend,
    pub max_file_size_bytes: u64,
    pub timeout_ms: u64,
}

const DISABLED: ParseFailure = ParseFailure {
    code: "UNSUPPORTED_EXTENSION",
    message: "Legacy Office parsing is disabled",
    retryable: false,
};

pub fn parse(
    request: &ParseRequest<OfficeParseProfile>,
) -> Result<ParseResult, Box<WorkerDiagnostic>> {
    parse_with_routes(request, None)
}

pub fn parse_with_routes(
    request: &ParseRequest<OfficeParseProfile>,
    scan: Option<(Instant, &[OfficeRoute])>,
) -> Result<ParseResult, Box<WorkerDiagnostic>> {
    let started = Instant::now();
    let error = |failure: ParseFailure| {
        Box::new(WorkerDiagnostic {
            error_code: failure.code.into(),
            message: failure.message.into(),
            retryable: failure.retryable,
            stage: DiagnosticStage::Parse.as_str().into(),
            file_path: Some(request.file_path.clone()),
            backend: Some(request.backend.as_str().into()),
        })
    };
    request.validate().map_err(|_| {
        error(ParseFailure {
            code: ErrorCode::ParserInvalidPayload.as_str(),
            message: "Office parse request is invalid",
            retryable: false,
        })
    })?;
    let enabled = request.parser_limits.legacy_extensions_enabled;
    if !enabled && ParserBackend::is_legacy_extension(&request.file_type) {
        return Err(error(DISABLED));
    }
    let deadline = started + Duration::from_millis(request.remaining_timeout_ms);
    let path = Path::new(&request.file_path);
    let size_limit = if request.file_type == ".xlsx" {
        request.max_file_size_bytes.min(MAX_XLSX_FILE_BYTES)
    } else {
        request.max_file_size_bytes
    };
    check_time(deadline).map_err(|_| error(TIMED_OUT))?;
    let metadata = fs::metadata(path).map_err(|_| error(READ_FAILED))?;
    if !metadata.is_file() {
        return Err(error(INVALID_OFFICE));
    }
    if metadata.len() > size_limit {
        return Err(error(TOO_LARGE));
    }
    if source_version_from_metadata(&metadata).as_ref().ok()
        != Some(&request.expected_source_version)
    {
        return Err(error(SOURCE_CHANGED));
    }
    check_time(deadline).map_err(|_| error(TIMED_OUT))?;
    let file = File::open(path).map_err(|_| error(READ_FAILED))?;
    let opened = file.metadata().map_err(|_| error(READ_FAILED))?;
    if !opened.is_file()
        || source_version_from_metadata(&opened).as_ref().ok()
            != Some(&request.expected_source_version)
    {
        return Err(error(SOURCE_CHANGED));
    }
    let admit = |format: &str| {
        if !enabled && ParserBackend::is_legacy_extension(format) {
            return Err(DISABLED);
        }
        if format == ".xlsx" && opened.len() > MAX_XLSX_FILE_BYTES {
            return Err(TOO_LARGE);
        }
        let Some((start, routes)) = scan else {
            return Ok(deadline);
        };
        let route = routes
            .iter()
            .find(|route| route.extension == format && route.backend.supports(format))
            .ok_or(ParseFailure {
                code: ErrorCode::ProfileRouteInvariant.as_str(),
                message: "Detected Office format is not permitted",
                retryable: false,
            })?;
        if opened.len() > route.max_file_size_bytes {
            return Err(TOO_LARGE);
        }
        let end = deadline.min(start + Duration::from_millis(route.timeout_ms));
        check_time(end).map_err(|_| TIMED_OUT)?;
        Ok(end)
    };
    let (parsed, detected, deadline) = std::panic::catch_unwind(|| {
        let mut input = OfficeInput {
            limits: &request.parser_limits,
            deadline,
        };
        let mut detected = None;
        let result = input.parse(file, opened.len(), |format| {
            detected = ParserBackend::for_extension(format, enabled);
            admit(format)
        });
        (result, detected, input.deadline)
    })
    .unwrap_or((Err(INVALID_OFFICE), None, deadline));
    let detected_error = |failure| {
        let mut diagnostic = error(failure);
        if let Some(backend) = detected {
            diagnostic.backend = Some(backend.as_str().into());
        }
        diagnostic
    };
    // No opaque library result is admitted after the time budget expires.
    check_time(deadline).map_err(|_| detected_error(TIMED_OUT))?;
    let observed_source_version = fs::metadata(path)
        .and_then(|metadata| source_version_from_metadata(&metadata))
        .map_err(|_| detected_error(SOURCE_CHANGED))?;
    if observed_source_version != request.expected_source_version {
        return Err(detected_error(SOURCE_CHANGED));
    }
    check_time(deadline).map_err(|_| detected_error(TIMED_OUT))?;
    let (content, audit, truncated) = parsed.map_err(detected_error)?;
    let parser_backend = detected.ok_or_else(|| error(INVALID_OFFICE))?;
    Ok(ParseResult {
        file_path: request.file_path.clone(),
        file_type: request.file_type.clone(),
        content,
        evidence_audit: Some(audit),
        parser_backend,
        worker_lane: parser_backend.lane(),
        truncated,
        duration_ms: started.elapsed().as_millis() as u64,
        observed_source_version,
    })
}

impl OfficeInput<'_> {
    fn spreadsheet_budget(&self, xls: bool) -> spreadsheet::XlsxBudget {
        spreadsheet::XlsxBudget {
            deadline: self.deadline,
            max_sheets: self.limits.excel_max_sheets as usize,
            max_rows: self.limits.excel_max_rows as usize + usize::from(xls),
            max_columns: self.limits.excel_max_columns as usize,
            max_chars: self.limits.document_excerpt_max_chars as usize,
        }
    }

    fn parse(
        &mut self,
        file: File,
        size: u64,
        admit: impl FnOnce(&str) -> Result<Instant, ParseFailure>,
    ) -> Result<OfficeContent, ParseFailure> {
        let mut reader = CheckedReader::new(file, self.deadline);
        let read_deadline = reader.read_deadline();
        let select = |format: &str| {
            self.deadline = admit(format)?;
            read_deadline.set(self.deadline);
            Ok(self.deadline)
        };
        let mut signature = [0; 8];
        reader
            .read_exact(&mut signature)
            .map_err(|_| INVALID_OFFICE)?;
        reader.rewind().map_err(|_| READ_FAILED)?;
        if signature.starts_with(b"PK") {
            let mut zip = parts::open_package(reader, size).map_err(|_| INVALID_OFFICE)?;
            let format = parts::detect_format(&zip)?;
            let parts = parts::IndexedParts::new(&mut zip, PartBudget::new(select(format)?));
            if format == ".xlsx" {
                return xlsx::parse(parts, &self.spreadsheet_budget(false))
                    .map_err(|_| INVALID_OFFICE);
            }
            return documents::parse(self, parts, format).map_err(|reason| {
                let message = [
                    "Office XML event limit",
                    "Office XML token or nesting limit",
                    "Office row, cell or paragraph limit",
                    "Office text parts exceed their decompression budget",
                ]
                .into_iter()
                .find(|message| *message == reason)
                .unwrap_or(INVALID_OFFICE.message);
                ParseFailure {
                    message,
                    ..INVALID_OFFICE
                }
            });
        }
        if signature != [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1] {
            return Err(INVALID_OFFICE);
        }
        match legacy::read_compound_file(reader, select).map_err(|_| INVALID_OFFICE)? {
            legacy::CompoundPayload::Workbook(file) => {
                let parts = PartBudget::new(self.deadline);
                legacy::parse_xls(file, parts, &self.spreadsheet_budget(true))
                    .map_err(|_| INVALID_OFFICE)
            }
            legacy::CompoundPayload::Document(format, file) => {
                documents::parse_legacy(self, file, format).map_err(|_| INVALID_OFFICE)
            }
            legacy::CompoundPayload::Denied(error) => Err(error),
        }
    }
}
