use daily_parsers::{contract::WorkerDiagnostic, pdf_wire::InspectAndExtract};
use pdfium_render::prelude::{PdfiumError, PdfiumInternalError};

#[derive(Debug, thiserror::Error)]
pub(super) enum PdfError {
    #[error("PDFIUM_UNAVAILABLE: {0}")]
    Library(#[from] std::io::Error),
    #[error("PDF_PARSE_FAILED: {0}")]
    Native(#[from] PdfiumError),
    #[error("FPDF_ERR_FORMAT")]
    InvalidPdf,
    #[error("FPDF_ERR_PASSWORD")]
    Protected,
    #[error("PDF source could not be read")]
    SourceIo,
    #[error("PDF source identity changed")]
    SourceChanged,
    #[error("PDF page window is invalid")]
    Pages,
    #[error("PDF document has no pages")]
    NoPages,
    #[error("PDF source exceeds the size limit")]
    TooLarge,
    #[error("PDF request is invalid")]
    Request,
    #[error("PDF request exceeded its deadline")]
    Timeout,
    #[error("PDF_OCR_UNAVAILABLE")]
    OcrUnavailable,
    #[cfg(feature = "ocr")]
    #[error("PDF_OCR_PAGE_LIMIT")]
    OcrLimits,
    #[error("PDF_OCR_PAGE_NOT_IMAGE_ONLY")]
    OcrIneligible,
    #[cfg(feature = "ocr")]
    #[error("PDF_OCR_MODEL_MISSING")]
    OcrModelMissing,
    #[cfg(feature = "ocr")]
    #[error("PDF_OCR_MODEL_MISMATCH")]
    OcrModelMismatch,
    #[cfg(feature = "ocr")]
    #[error("PDF_OCR_FAILED")]
    OcrFailed,
}

impl PdfError {
    pub(super) fn from_native_open(error: PdfiumError) -> Self {
        match error {
            PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FormatError) => {
                Self::InvalidPdf
            }
            PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
                Self::Protected
            }
            error => Self::Native(error),
        }
    }

    pub(super) fn diagnostic(&self, request: &InspectAndExtract) -> WorkerDiagnostic {
        let (code, retryable) = match self {
            Self::Protected => ("PDF_PROTECTED", false),
            Self::SourceIo => ("PARSER_START_FAILED", true),
            Self::SourceChanged => ("SOURCE_VERSION_CHANGED", true),
            Self::TooLarge => ("FILE_TOO_LARGE", false),
            Self::Request | Self::Pages => ("PARSER_INVALID_PAYLOAD", false),
            Self::Timeout => ("PARSER_TIMEOUT", true),
            Self::OcrIneligible => ("PARSER_INVALID_PAYLOAD", false),
            #[cfg(feature = "ocr")]
            Self::OcrLimits => ("PARSER_INVALID_PAYLOAD", false),
            _ => ("PARSER_FAILED", false),
        };
        WorkerDiagnostic {
            error_code: code.into(),
            message: self.to_string(),
            retryable,
            stage: if retryable { "process" } else { "parse" }.into(),
            file_path: Some(request.parse.file_path.clone()),
            backend: Some(request.parse.backend.as_str().into()),
        }
    }
}
