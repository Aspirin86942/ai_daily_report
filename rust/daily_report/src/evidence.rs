//! Evidence identities and sending permissions shared by personal reporting.
pub use crate::reports::data::EvidenceRef;
use crate::{config::AppConfig, reports::data::ReportSource, ReportError};
use daily_parsers::{
    contract::{ParserBackend, WorkerLane},
    discovery::lower_extension,
    settings::NormalizedScannerSettings,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn comparable(path: &Path) -> String {
    crate::infra::fs::strip_verbatim_prefix(&path.to_string_lossy())
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}
fn within(path: &Path, root: &Path) -> bool {
    let path = comparable(path);
    let root = comparable(root);
    path == root
        || path
            .strip_prefix(&root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

pub fn permitted(config: &AppConfig, path: &Path) -> bool {
    EvidencePermissions::new(config).is_some_and(|policy| policy.permits(path))
}

pub(crate) struct EvidencePermissions<'a> {
    config: &'a AppConfig,
    profile: NormalizedScannerSettings,
    excluded: Vec<PathBuf>,
}

impl<'a> EvidencePermissions<'a> {
    pub fn new(config: &'a AppConfig) -> Option<Self> {
        let profile = crate::scan::config::normalize_scanner_settings(
            &config.scanner,
            daily_parsers::settings::ReportMode::Daily,
        )
        .ok()?;
        let excluded = profile
            .discovery
            .excluded_dirs
            .iter()
            .map(PathBuf::from)
            .collect();
        Some(Self {
            config,
            profile,
            excluded,
        })
    }

    pub fn permits(&self, path: &Path) -> bool {
        let config = self.config;
        // Additional roots stay local until explicitly granted, including nested roots.
        let allowed = config
            .archive
            .model_roots
            .iter()
            .any(|root| within(path, root))
            || config.archive.allow_work_dir_for_model
                && within(path, &config.paths.work_dir)
                && !config.archive.roots.iter().any(|root| within(path, root));
        if !allowed {
            return false;
        }
        daily_parsers::discovery::archived_path_allowed(
            path,
            &config.paths.work_dir,
            &self.profile.discovery.allowed_extensions,
            &self.profile.discovery.ignored_patterns,
            &self.excluded,
        )
        .unwrap_or(false)
    }

    fn permits_source(&self, path: &Path, source: &ReportSource, detected: Option<&str>) -> bool {
        if !self.permits(path) {
            return false;
        }
        let original = lower_extension(path);
        let actual = detected.map_or_else(|| original.clone(), |format| format!(".{format}"));
        let office = |extension: &str| {
            ParserBackend::for_extension(extension, true)
                .filter(|parser| parser.lane() == WorkerLane::RustOfficeInProcess)
        };
        let Some(planned) = office(&original) else {
            return office(&actual).is_none()
                && source.extension.as_deref().and_then(office).is_none();
        };
        if source
            .extension
            .as_deref()
            .is_some_and(|ext| !ext.eq_ignore_ascii_case(&original))
            || (ParserBackend::is_legacy_extension(&original)
                && !self.profile.parse.office.legacy_extensions_enabled)
        {
            return false;
        }
        let lane = source.worker_lane.as_deref();
        let historical = lane == Some(WorkerLane::RustOfficeProcessV3.as_str());
        if actual == original {
            return historical
                || lane.is_none()
                || (lane == Some(planned.lane().as_str())
                    && source.parser_backend.as_deref() == Some(planned.as_str()));
        }
        let Some(route) = crate::scan::office_route(&self.profile, path, &original, &actual) else {
            return false;
        };
        source.extension.is_some()
            && source.size_bytes <= route.max_file_size_bytes
            && source.parser_backend.as_deref() == Some(route.backend.as_str())
            && (lane == Some(route.backend.lane().as_str())
                || (planned == route.backend && historical))
    }
}

pub(crate) fn permission_denied() -> ReportError {
    ReportError::new("ARCHIVE_MODEL_PERMISSION_DENIED", "来源当前未获使用许可")
}

pub(crate) fn require_permission<'a>(
    config: Option<&AppConfig>,
    sources: impl Iterator<Item = &'a ReportSource>,
) -> Result<(), ReportError> {
    if denied_sources(config, sources)?.is_empty() {
        Ok(())
    } else {
        Err(permission_denied())
    }
}

pub(crate) fn denied_sources<'a>(
    config: Option<&AppConfig>,
    sources: impl Iterator<Item = &'a ReportSource>,
) -> Result<BTreeSet<String>, ReportError> {
    let mut files = sources.filter(|s| s.source_kind == "file").peekable();
    let mut denied = BTreeSet::new();
    if files.peek().is_none() {
        return Ok(denied);
    }
    let config = config.ok_or_else(permission_denied)?;
    let current = AppConfig::load(&config.program_dir, Some(&config.config_dir))?;
    let initial = EvidencePermissions::new(config);
    let active = EvidencePermissions::new(&current);
    let mut checked = BTreeMap::new();
    for source in files {
        let path = source.coverage_limits["personal"]["absolute_path"]
            .as_str()
            .ok_or_else(|| {
                ReportError::new("ARCHIVE_MODEL_PERMISSION_DENIED", "缺少来源权限信息")
            })?;
        let detected = source.coverage_limits["evidence_audit"]["detected_format"].as_str();
        let identity = (
            path,
            source.extension.as_deref(),
            detected,
            source.parser_backend.as_deref(),
            source.worker_lane.as_deref(),
            source.size_bytes,
        );
        let allowed = checked.entry(identity).or_insert_with(|| {
            [&initial, &active].into_iter().all(|policy| {
                policy
                    .as_ref()
                    .is_some_and(|policy| policy.permits_source(Path::new(path), source, detected))
            })
        });
        if !*allowed {
            denied.insert(source.source_id.clone());
        }
    }
    Ok(denied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_admission_preserves_historical_lanes_and_checks_each_frozen_route() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir(root.join("config")).unwrap();
        std::fs::create_dir(root.join("work")).unwrap();
        std::fs::write(
            root.join("config/settings.yaml"),
            "paths:\n  work_dir: work\narchive:\n  allow_work_dir_for_model: true\n",
        )
        .unwrap();
        let config = AppConfig::load_with_env(root, None, &BTreeMap::new()).unwrap();
        let source = |extension: &str, format: &str, backend: &str, lane: &str| {
            let mut source = ReportSource::user("verified", chrono::Utc::now());
            let name = format!("sample{extension}");
            source.source_kind = "file".into();
            source.source_id = format!("{name}-{format}-{lane}");
            source.relative_path = Some(name.clone());
            source.extension = Some(extension.into());
            source.parser_backend = Some(backend.into());
            source.worker_lane = Some(lane.into());
            source.coverage_limits = serde_json::json!({
                "personal": {"absolute_path": config.paths.work_dir.join(name)},
                "evidence_audit": {"detected_format":format}
            });
            source
        };
        let old = "rust_office_process_v3";
        let current = "rust_office_in_process";
        let word = "rust_office_oxide_v2";
        let xlsx = "rust_xlsx_bounded_v2";
        let historical = [
            source(".docx", "docx", word, old),
            source(".pptx", "pptx", word, old),
            source(".xlsx", "xlsx", xlsx, old),
            source(".csv", "text", "light_text_v2", "rust_core"),
            source(".md", "markdown", "light_text_v2", "rust_core"),
            source(".pdf", "pdf", "rust_pdfium_v3", "rust_pdf_process_v3"),
            source(".pdf", "pdf", "rust_pdfium_ocr_v1", "rust_pdf_process_v3"),
            source(".xls", "docx", word, current),
        ];
        assert!(denied_sources(Some(&config), historical.iter())
            .unwrap()
            .is_empty());
        let denied = [
            source(".xls", "docx", word, old),
            source(".xls", "docx", xlsx, current),
            source(".xls", "doc", "rust_legacy_office_v3", current),
            source(".xls", "pdf", "rust_pdfium_v3", "rust_pdf_process_v3"),
            source(".pdf", "xlsx", xlsx, current),
            source(".txt", "docx", word, current),
        ];
        let all = historical.iter().chain(&denied);
        assert_eq!(
            denied_sources(Some(&config), all).unwrap(),
            denied.iter().map(|item| item.source_id.clone()).collect()
        );
    }

    #[test]
    fn verbatim_drive_and_unc_paths_match_their_regular_spelling() {
        for (verbatim, plain, root, verbatim_root) in [
            (
                r"\\?\C:\work\a.txt",
                r"C:\work\a.txt",
                r"c:\WORK",
                r"\\?\C:\work\",
            ),
            (
                r"\\?\UNC\server\share\a.txt",
                r"\\server\share\a.txt",
                r"\\server\share",
                r"\\?\UNC\SERVER\SHARE\",
            ),
        ] {
            assert_eq!(
                comparable(Path::new(verbatim)),
                comparable(Path::new(plain))
            );
            assert!(within(Path::new(verbatim), Path::new(root)));
            assert!(within(Path::new(plain), Path::new(verbatim_root)));
        }
        assert!(!within(
            Path::new(r"\\?\UNC\server\share-other\a.txt"),
            Path::new(r"\\server\share")
        ));
    }
}
