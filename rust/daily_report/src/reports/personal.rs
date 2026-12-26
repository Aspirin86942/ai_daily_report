//! Bounded personal summaries keep their evidence in the published report.
mod bounded;
mod detailed;
pub(crate) mod material;
mod views;
pub(crate) use bounded::bounded_body;

mod types;
pub use types::*;
