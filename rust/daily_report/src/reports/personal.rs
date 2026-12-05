//! Bounded personal summaries keep their evidence in the published report.
mod bounded;
mod detailed;
mod material;
mod views;
pub(crate) use bounded::bounded_body;
pub(crate) use material::{compact_ranges_label, context_visible, range_label};

mod types;
pub use types::*;
