use crate::contract::{AuditTextBuilder, ParsedContentAudit, OFFICE_CONTENT_MISSING_MESSAGE};
use crate::settings::{ErrorCode, OfficeParseProfile};
use std::{io, time::Instant};

pub(super) type OfficeContent = (String, ParsedContentAudit, bool);

pub(super) struct OfficeInput<'a> {
    pub(super) limits: &'a OfficeParseProfile,
    pub(super) deadline: Instant,
}

pub(super) struct ParseFailure {
    pub(super) code: &'static str,
    pub(super) message: &'static str,
    pub(super) retryable: bool,
}

pub(super) const INVALID_OFFICE: ParseFailure = ParseFailure {
    code: ErrorCode::ParserFailed.as_str(),
    message: "Office format or structure is invalid or exceeds the parser resource limit",
    retryable: false,
};
pub(super) const CONTENT_MISSING: ParseFailure = ParseFailure {
    message: OFFICE_CONTENT_MISSING_MESSAGE,
    ..INVALID_OFFICE
};
pub(super) const TIMED_OUT: ParseFailure = ParseFailure {
    code: ErrorCode::ParserTimeout.as_str(),
    message: "Office parsing reached its deadline",
    retryable: true,
};
pub(super) const TOO_LARGE: ParseFailure = ParseFailure {
    code: ErrorCode::FileTooLarge.as_str(),
    message: "file exceeds the Office size limit",
    retryable: false,
};
pub(super) const SOURCE_CHANGED: ParseFailure = ParseFailure {
    code: ErrorCode::SourceVersionChanged.as_str(),
    message: "file source version changed or became unavailable",
    retryable: true,
};
pub(super) const READ_FAILED: ParseFailure = ParseFailure {
    code: ErrorCode::ParserFailed.as_str(),
    message: "Office file could not be read",
    retryable: true,
};

impl OfficeInput<'_> {
    pub(super) fn builder(&self, format: &str) -> AuditTextBuilder {
        AuditTextBuilder::new(
            self.limits.document_excerpt_max_chars,
            format.trim_start_matches('.'),
        )
    }
}

pub(super) fn check_time(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

pub(super) fn escape_markdown_cell(value: String) -> String {
    let trimmed = value.trim();
    if trimmed.contains(['\r', '\n', '|']) {
        trimmed.replace(['\r', '\n'], " ").replace('|', "\\|")
    } else if trimmed.len() != value.len() {
        trimmed.to_owned()
    } else {
        value
    }
}
