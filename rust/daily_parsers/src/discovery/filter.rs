use chrono::{DateTime, NaiveDate, Utc};
use glob::Pattern;
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    borrow::Cow,
    collections::HashSet,
    path::{Path, PathBuf},
};

#[derive(Debug, Deserialize)]
pub struct DiscoveryRequest {
    pub work_dir: PathBuf,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    #[serde(default)]
    pub window_start_utc: Option<DateTime<Utc>>,
    #[serde(default)]
    pub window_end_utc: Option<DateTime<Utc>>,
    #[serde(default)]
    pub follow_symlinks: bool,
    pub allowed_extensions: Vec<String>,
    pub ignored_patterns: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_optional_path_list")]
    pub excluded_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DiscoveredFileOut {
    pub file_identity: String,
    pub path: String,
    pub extension: String,
    pub modified_at: String,
    pub size_bytes: u64,
    pub source_version: String,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryIssueKind {
    Walk,
    Metadata,
    ModifiedTime,
    Canonicalize,
    AbsolutePath,
    Alias,
    LinkExcluded,
    CloudUnavailable,
    UnknownReparse,
    OutsideRoot,
    Budget,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DiscoveryIssue {
    pub kind: DiscoveryIssueKind,
    pub path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct DiscoveryReport {
    pub files: Vec<DiscoveredFileOut>,
    pub issues: Vec<DiscoveryIssue>,
}

impl DiscoveryReport {
    pub(super) fn record_cloud_unavailable(&mut self, path: &Path) {
        self.record_issue(
            DiscoveryIssueKind::CloudUnavailable,
            path,
            "cloud content unavailable locally; no hydration attempted".into(),
        );
    }

    pub(super) fn record_issue(&mut self, kind: DiscoveryIssueKind, path: &Path, message: String) {
        self.issues.push(path_issue(kind, path, message));
    }
}

pub(super) fn path_issue(kind: DiscoveryIssueKind, path: &Path, message: String) -> DiscoveryIssue {
    DiscoveryIssue {
        kind,
        path: Some(contract_path_string(path)),
        message,
    }
}

fn deserialize_optional_path_list<'de, D>(deserializer: D) -> Result<Vec<PathBuf>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Vec<PathBuf>>::deserialize(deserializer)?.unwrap_or_default())
}

pub(super) fn contract_path_string(path: &Path) -> String {
    #[cfg(windows)]
    {
        normalize_contract_path_text(path.to_string_lossy().as_ref())
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}

pub fn strip_verbatim_prefix(text: &str) -> Cow<'_, str> {
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        Cow::Owned(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        Cow::Borrowed(rest)
    } else {
        Cow::Borrowed(text)
    }
}

pub fn normalize_contract_path_text(value: &str) -> String {
    strip_verbatim_prefix(value).into_owned()
}

pub(super) fn has_allowed_extension(file_name_lower: &str, allowed_extensions: &[String]) -> bool {
    allowed_extensions
        .iter()
        .any(|extension| file_name_lower.ends_with(extension))
}

pub(super) fn matches_ignored_pattern(file_name_lower: &str, patterns: &[Pattern]) -> bool {
    patterns
        .iter()
        .any(|pattern| pattern.matches(file_name_lower))
}

pub(super) fn excluded_names(paths: &[PathBuf]) -> HashSet<String> {
    paths
        .iter()
        .filter(|path| path.components().count() == 1)
        .filter_map(|path| path.to_str().map(str::to_lowercase))
        .collect()
}

pub(super) fn is_excluded_dir(path: &Path, excluded_dirs: &[PathBuf]) -> bool {
    excluded_dirs.iter().any(|dir| path.starts_with(dir))
}
