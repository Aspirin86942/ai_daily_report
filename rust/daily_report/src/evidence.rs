//! Evidence identities and sending permissions shared by personal reporting.
pub use crate::reports::data::EvidenceRef;
use crate::{
    config::AppConfig,
    reports::{
        data::{CoverageGap, ReportSource},
        personal::PersonalReport,
    },
    ReportError,
};
use daily_parsers::{
    contract::{ParserBackend, WorkerLane},
    discovery::{lower_extension, ArchivedPathFilter},
    settings::NormalizedScannerSettings,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn comparable(path: &Path) -> PathBuf {
    let text = crate::infra::fs::strip_verbatim_prefix(&path.to_string_lossy())
        .replace('\\', "/")
        .to_lowercase();
    let mut result = PathBuf::new();
    for part in Path::new(&text).components() {
        if part == std::path::Component::ParentDir {
            result.pop();
        } else {
            result.push(part);
        }
    }
    result
}

pub fn permitted(config: &AppConfig, path: &Path) -> bool {
    EvidencePermissions::new(config).is_some_and(|policy| policy.permits(path))
}

#[derive(PartialEq, Eq)]
pub(crate) struct EvidencePermissions<'a> {
    root: &'a Path,
    work: Option<PathBuf>,
    model_roots: Vec<PathBuf>,
    local_roots: Vec<PathBuf>,
    profile: NormalizedScannerSettings,
    filter: ArchivedPathFilter,
}

impl<'a> EvidencePermissions<'a> {
    pub fn new(config: &'a AppConfig) -> Option<Self> {
        let profile = crate::scan::config::normalize_scanner_settings(
            &config.scanner,
            daily_parsers::settings::ReportMode::Daily,
        )
        .ok()?;
        let rules = &profile.discovery;
        let paths = |roots: &[PathBuf]| roots.iter().map(|path| comparable(path)).collect();
        let excluded: Vec<_> = rules.excluded_dirs.iter().map(PathBuf::from).collect();
        let filter = ArchivedPathFilter::new(
            &rules.allowed_extensions,
            &rules.ignored_patterns,
            &excluded,
        )
        .ok()?;
        Some(Self {
            root: &config.paths.work_dir,
            work: config
                .archive
                .allow_work_dir_for_model
                .then(|| comparable(&config.paths.work_dir)),
            model_roots: paths(&config.archive.model_roots),
            local_roots: paths(&config.archive.roots),
            profile,
            filter,
        })
    }

    pub fn permits(&self, path: &Path) -> bool {
        let key = comparable(path);
        let within = |root: &PathBuf| !root.as_os_str().is_empty() && key.starts_with(root);
        // Additional roots stay local until explicitly granted, including nested roots.
        let allowed = self.model_roots.iter().any(within)
            || self.work.as_ref().is_some_and(within) && !self.local_roots.iter().any(within);
        allowed && self.filter.allows(path, self.root).unwrap_or(false)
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

fn permission_denied() -> ReportError {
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

/// 仅用于仍可重建附件的历史详版输入。先检查全部引用，再成对移除已撤权的补充材料。
pub(crate) fn enforce_detailed_permissions(
    config: &AppConfig,
    report: &mut PersonalReport,
) -> Result<(), ReportError> {
    let denied = denied_sources(Some(config), report.sources.iter())?;
    if denied.is_empty() {
        return Ok(());
    }
    if report
        .items
        .iter()
        .flat_map(|item| &item.source_ids)
        .any(|id| denied.contains(id))
    {
        return Err(permission_denied());
    }
    report
        .sources
        .retain(|source| !denied.contains(&source.source_id));
    report.evidence.retain(|id, _| !denied.contains(id));
    report.quality = "partial".into();
    report.gaps.push(CoverageGap::new(
        "PUBLISH_PERMISSION_CHANGED",
        "publish",
        None,
        &format!(
            "{} 个补充材料块的使用权限已变更，发布时已省略。",
            denied.len()
        ),
    ));
    Ok(())
}

fn denied_sources<'a>(
    config: Option<&AppConfig>,
    sources: impl Iterator<Item = &'a ReportSource>,
) -> Result<BTreeSet<String>, ReportError> {
    let mut files = sources
        .filter(|s| s.source_kind == ReportSource::FILE_KIND)
        .peekable();
    let mut denied = BTreeSet::new();
    if files.peek().is_none() {
        return Ok(denied);
    }
    let config = config.ok_or_else(permission_denied)?;
    let current = AppConfig::load(&config.program_dir, Some(&config.config_dir))?;
    let mut policies = vec![
        EvidencePermissions::new(config),
        EvidencePermissions::new(&current),
    ];
    policies.dedup();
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
            policies.iter().all(|policy| {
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
    fn the_same_path_requires_both_initial_and_current_permission() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let work = root.join("work");
        std::fs::create_dir_all(work.join("local")).unwrap();
        std::fs::create_dir(root.join("config")).unwrap();
        let load = |deny: bool| {
            let settings = serde_json::json!({
                "paths": {"work_dir":work},
                "scanner": {"excluded_dirs": if deny {vec!["local"]} else {vec![]}}
            });
            std::fs::write(root.join("config/settings.yaml"), settings.to_string()).unwrap();
            AppConfig::load_with_env(root, None, &BTreeMap::new()).unwrap()
        };
        let mut sources = ["local/a.md", "local/a.md", "b.md"].map(|name| {
            let mut item = ReportSource::user("sample", chrono::Utc::now());
            item.source_kind = "file".into();
            item.source_id = name.into();
            item.coverage_limits =
                serde_json::json!({"personal":{"absolute_path":work.join(name)}});
            item
        });
        sources[1].source_id = "other-block".into();
        for first in [true, false] {
            let initial = load(first);
            for second in [false, true, false] {
                load(second);
                let denied = denied_sources(Some(&initial), sources.iter()).unwrap();
                let expected = if first || second {
                    BTreeSet::from(["local/a.md".to_string(), "other-block".to_string()])
                } else {
                    BTreeSet::new()
                };
                assert_eq!(denied, expected);
            }
        }
    }

    #[test]
    fn exclusions_are_evaluated_when_each_source_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let work = root.join("work");
        let selected = work.join("reports");
        let excluded = work.join("policy/current");
        std::fs::create_dir_all(&selected).unwrap();
        std::fs::create_dir_all(excluded.parent().unwrap()).unwrap();
        std::fs::create_dir(root.join("config")).unwrap();
        let settings = serde_json::json!({
            "paths":{"work_dir":work},
            "scanner":{"excluded_dirs":["policy/current"]}
        });
        std::fs::write(root.join("config/settings.yaml"), settings.to_string()).unwrap();
        let config = AppConfig::load_with_env(root, None, &BTreeMap::new()).unwrap();
        let policy = EvidencePermissions::new(&config).unwrap();
        let path = selected.join("absent.md");
        assert!(policy.permits(&path));
        std::fs::create_dir(&excluded).unwrap();
        assert!(policy.permits(&path));
        std::fs::rename(&excluded, work.join("policy/other")).unwrap();
        crate::test_redirect::symlink_directory(&selected, &excluded);
        assert!(!policy.permits(&path));
        std::fs::rename(&excluded, work.join("policy/moved")).unwrap();
        assert!(policy.permits(&path));
    }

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
        let mut restricted = config.clone();
        let work = &restricted.paths.work_dir;
        restricted.archive.roots = vec![work.join("local")];
        let permissions = EvidencePermissions::new(&restricted).unwrap();
        assert!(permissions.permits(&work.join("nested/../public.xlsx")));
        assert!(!permissions.permits(&work.join("nested/../local/a.xlsx")));
        assert!(!permissions.permits(&work.join("../other/a.xlsx")));
        assert!(!permissions.permits(&work.with_file_name("work-two").join("a.xlsx")));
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
        let within = |path: &Path, root: &Path| comparable(path).starts_with(comparable(root));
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
