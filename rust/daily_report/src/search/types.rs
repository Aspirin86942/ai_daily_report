use crate::{types::SearchKind, ReportError};
use chrono::NaiveDate;
use serde_json::Value;
use std::ops::Deref;

pub(super) const MAX_FRAGMENT_CHARS: usize = 4000;
pub(super) const SEARCH_DB_ERROR: &str = "SEARCH_DB_ERROR";
pub(super) const SEARCH_INDEX_ERROR: &str = "SEARCH_INDEX_ERROR";

#[derive(Default, serde::Serialize)]
pub(super) struct IndexSummary {
    pub(super) index_rebuilt: bool,
    pub(super) source_rows_read: u64,
    pub(super) source_count: i64,
    pub(super) indexed_fragments: i64,
    pub(super) skipped_reports: i64,
}

/// Parameters for report search and index rebuilding.
#[derive(Clone, Copy)]
pub struct SearchOptions<'a> {
    pub query: Option<&'a str>,
    pub phrase: bool,
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    pub kind: SearchKind,
    pub source: Option<&'a str>,
    pub limit: u32,
    pub reindex: bool,
}

/// Provides the search options borrowed from a request.
pub trait SearchRequest {
    fn options(&self) -> SearchOptions<'_>;
}

impl SearchRequest for SearchOptions<'_> {
    fn options(&self) -> SearchOptions<'_> {
        *self
    }
}

impl<T: Deref<Target: SearchRequest> + ?Sized> SearchRequest for T {
    fn options(&self) -> SearchOptions<'_> {
        self.deref().options()
    }
}

pub(super) struct Fragment {
    pub(super) title: String,
    pub(super) body: String,
    pub(super) sources: String,
    pub(super) location: Option<Value>,
    pub(super) literals: String,
}

pub(super) fn index_error(error: impl std::fmt::Display) -> ReportError {
    ReportError::new(SEARCH_INDEX_ERROR, format!("检索索引操作失败：{error}"))
}

pub(super) fn source_error(error: impl std::fmt::Display) -> ReportError {
    ReportError::new(SEARCH_DB_ERROR, format!("只读报告库读取失败：{error}"))
}
