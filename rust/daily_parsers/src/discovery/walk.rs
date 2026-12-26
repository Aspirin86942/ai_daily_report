use super::access::{self, EntryAccess};
use super::filter::{
    has_allowed_extension, is_excluded_dir, matches_ignored_pattern, DiscoveryIssueKind,
    DiscoveryReport, DiscoveryRequest,
};
use glob::Pattern;
use std::{
    fs::{self, Metadata},
    io,
    path::{Path, PathBuf},
};

pub(super) fn visit_files(
    request: &DiscoveryRequest,
    root: &Path,
    excluded: &[PathBuf],
    patterns: &[Pattern],
    check: &impl Fn(&Path) -> io::Result<()>,
    report: &mut DiscoveryReport,
    mut visit: impl FnMut(PathBuf, &Metadata, EntryAccess, &mut DiscoveryReport) -> io::Result<()>,
) -> io::Result<()> {
    let extensions: Vec<_> = request
        .allowed_extensions
        .iter()
        .map(|value| value.to_lowercase())
        .collect();
    let excluded_names = super::filter::excluded_names(&request.excluded_dirs);
    let mut pending = vec![(request.work_dir.clone(), Vec::<PathBuf>::new())];
    while let Some((dir, mut ancestors)) = pending.pop() {
        check(&dir)?;
        let resolved = match fs::canonicalize(&dir) {
            Ok(path) if path.starts_with(root) => path,
            Ok(_) => {
                report.record_issue(
                    DiscoveryIssueKind::OutsideRoot,
                    &dir,
                    "directory is outside work_dir".into(),
                );
                continue;
            }
            Err(error) => {
                report.record_issue(DiscoveryIssueKind::Walk, &dir, error.to_string());
                continue;
            }
        };
        // A queued directory may have changed since enumeration.
        if dir != request.work_dir && is_excluded_dir(&resolved, excluded) {
            continue;
        }
        if request.follow_symlinks {
            if ancestors.contains(&resolved) {
                report.record_issue(
                    DiscoveryIssueKind::Walk,
                    &dir,
                    "directory link cycle".into(),
                );
                continue;
            }
            ancestors.push(resolved.clone());
        }
        check(&dir)?;
        let mut entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                report.record_issue(DiscoveryIssueKind::Walk, &dir, error.to_string());
                continue;
            }
        };
        loop {
            check(&dir)?;
            let entry = match entries.next() {
                None => break,
                Some(Ok(entry)) => entry,
                Some(Err(error)) => {
                    report.record_issue(DiscoveryIssueKind::Walk, &dir, error.to_string());
                    continue;
                }
            };
            let path = entry.path();
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy().to_lowercase();
            check(&path)?;
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(error) => {
                    report.record_issue(DiscoveryIssueKind::Walk, &path, error.to_string());
                    continue;
                }
            };
            let directory_or_link = kind.is_dir() || kind.is_symlink();
            if directory_or_link && excluded_names.contains(&name) {
                continue;
            }
            let eligible = has_allowed_extension(&name, &extensions)
                && !matches_ignored_pattern(&name, patterns);
            if !directory_or_link && !eligible {
                continue;
            }
            check(&path)?;
            let inspected = access::inspect_entry(&entry);
            if !excluded.is_empty() && directory_or_link {
                check(&path)?;
                let comparable = if matches!(&inspected, Ok((EntryAccess::Local, _))) {
                    resolved.join(&file_name)
                } else {
                    fs::canonicalize(&path).unwrap_or_else(|_| path.clone())
                };
                if is_excluded_dir(&comparable, excluded) {
                    continue;
                }
            }
            // 普通项保留枚举时的类型。只有已准入的链接改用目标类型，筛选和报告仍用链接名。
            let (kind, access, metadata) = match inspected {
                Ok((EntryAccess::CloudUnavailable, metadata)) if eligible && kind.is_file() => {
                    (kind, EntryAccess::CloudUnavailable, metadata)
                }
                Ok((access @ (EntryAccess::Local | EntryAccess::LocalCloud), metadata)) => {
                    (kind, access, metadata)
                }
                Ok((EntryAccess::Link, _)) if request.follow_symlinks => {
                    let Some(metadata) = link_metadata(&path, root, check, report)? else {
                        continue;
                    };
                    (metadata.file_type(), EntryAccess::Link, metadata)
                }
                Ok((EntryAccess::Link, _)) => {
                    report.record_issue(
                        DiscoveryIssueKind::LinkExcluded,
                        &path,
                        "link traversal disabled".into(),
                    );
                    continue;
                }
                Ok((EntryAccess::CloudUnavailable, _)) => {
                    report.record_cloud_unavailable(&path);
                    continue;
                }
                Ok((EntryAccess::UnknownReparse, _)) => {
                    report.record_issue(
                        DiscoveryIssueKind::UnknownReparse,
                        &path,
                        "unknown reparse tag excluded".into(),
                    );
                    continue;
                }
                Err(_) => {
                    report.record_issue(
                        DiscoveryIssueKind::Metadata,
                        &path,
                        "cannot inspect entry metadata".into(),
                    );
                    continue;
                }
            };
            if kind.is_dir() {
                pending.push((path, ancestors.clone()));
            } else if eligible {
                visit(path, &metadata, access, report)?;
            }
        }
    }
    Ok(())
}

// 越界或无法解析的链接保留旧诊断。只有完成路径校验才能读取目标元数据，超时必须向上传播。
fn link_metadata(
    path: &Path,
    root: &Path,
    check: &impl Fn(&Path) -> io::Result<()>,
    report: &mut DiscoveryReport,
) -> io::Result<Option<Metadata>> {
    check(path)?;
    let target = match fs::canonicalize(path) {
        Ok(target) if target.starts_with(root) => target,
        _ => {
            report.record_issue(
                DiscoveryIssueKind::OutsideRoot,
                path,
                "link target is outside work_dir".into(),
            );
            return Ok(None);
        }
    };
    check(&target)?;
    match fs::metadata(&target) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) => {
            report.record_issue(DiscoveryIssueKind::Metadata, path, error.to_string());
            Ok(None)
        }
    }
}

#[cfg(windows)]
#[derive(Default)]
pub(super) struct RecheckBatch {
    paths: Vec<PathBuf>,
    pool: std::cell::OnceCell<Option<rayon::ThreadPool>>,
}

#[cfg(windows)]
impl RecheckBatch {
    pub(super) const CAPACITY: usize = 512;
    const PARALLEL_MIN: usize = 128;
    const MAX_WORKERS: usize = 4;

    pub(super) fn push(
        &mut self,
        path: PathBuf,
        report: &mut DiscoveryReport,
        check: &impl Fn(&Path) -> io::Result<()>,
        recheck: &(impl Fn(&Path, &mut DiscoveryReport) -> io::Result<()> + Sync),
    ) -> io::Result<()> {
        self.paths.push(path);
        if self.paths.len() == Self::CAPACITY {
            self.flush(report, check, recheck)?;
        }
        Ok(())
    }

    pub(super) fn flush(
        &mut self,
        report: &mut DiscoveryReport,
        check: &impl Fn(&Path) -> io::Result<()>,
        recheck: &(impl Fn(&Path, &mut DiscoveryReport) -> io::Result<()> + Sync),
    ) -> io::Result<()> {
        use rayon::prelude::*;

        if self.paths.len() >= Self::PARALLEL_MIN {
            check(&self.paths[0])?;
            let pool = self.pool.get_or_init(|| {
                let workers = std::thread::available_parallelism()
                    .ok()?
                    .get()
                    .min(Self::MAX_WORKERS);
                if workers < 2 {
                    return None;
                }
                rayon::ThreadPoolBuilder::new()
                    .num_threads(workers)
                    .build()
                    .ok()
            });
            if let Some(pool) = pool {
                let chunk_size = self.paths.len().div_ceil(pool.current_num_threads());
                // Contiguous chunks keep lookups in different directories when
                // the batch spans several directories.
                let paths = &self.paths;
                let chunks = pool.install(|| {
                    paths
                        .par_chunks(chunk_size)
                        .map(|chunk| {
                            let mut verified = DiscoveryReport::default();
                            let result = chunk
                                .iter()
                                .try_for_each(|path| recheck(path, &mut verified));
                            (verified, result)
                        })
                        .collect::<Vec<_>>()
                });
                self.paths.clear();
                let mut result = Ok(());
                for (verified, checked) in chunks {
                    report.files.extend(verified.files);
                    report.issues.extend(verified.issues);
                    result = result.and(checked);
                }
                return result;
            }
        }
        self.paths
            .drain(..)
            .try_for_each(|path| recheck(&path, report))
    }
}
