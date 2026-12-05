pub mod data;
pub mod period;
pub mod personal;
mod template;
pub(crate) use template::normalize_newlines;
#[cfg(test)]
pub(crate) use template::template_value;
pub use template::{environment, evidence_text};
