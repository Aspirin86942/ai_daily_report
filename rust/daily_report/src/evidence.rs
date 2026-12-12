//! Evidence identities and sending permissions shared by personal reporting.
pub use crate::reports::data::EvidenceRef;
use crate::{config::AppConfig, reports::data::ReportSource, ReportError};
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
    profile: daily_parsers::settings::DiscoveryProfile,
    excluded: Vec<PathBuf>,
}

impl<'a> EvidencePermissions<'a> {
    pub fn new(config: &'a AppConfig) -> Option<Self> {
        let profile = crate::scan::config::normalize_scanner_settings(
            &config.scanner,
            daily_parsers::settings::ReportMode::Daily,
        )
        .ok()?
        .discovery;
        let excluded = profile.excluded_dirs.iter().map(PathBuf::from).collect();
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
            &self.profile.allowed_extensions,
            &self.profile.ignored_patterns,
            &self.excluded,
        )
        .unwrap_or(false)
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
        let allowed = checked.entry(path).or_insert_with(|| {
            [&initial, &active].into_iter().all(|policy| {
                policy
                    .as_ref()
                    .is_some_and(|policy| policy.permits(Path::new(path)))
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
