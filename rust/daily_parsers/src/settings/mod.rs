//! Scanner configuration and shared scan metadata.

mod base;
mod diagnostic;
mod options;
mod pdf_audit;
mod profiles;

pub use base::*;
pub use diagnostic::*;
pub use options::*;
pub use pdf_audit::{pdf_extraction_pages, pdf_sample_pages, PdfPageAudit, PdfPageObservation};
pub(crate) use pdf_audit::{validate_pdf_policy, validate_text_window};
pub use profiles::*;

#[cfg(test)]
#[path = "../../tests/unit/settings.rs"]
mod tests;
