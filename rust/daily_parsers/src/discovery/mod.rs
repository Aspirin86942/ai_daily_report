use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use glob::Pattern;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io;
use std::ops::{Range, RangeInclusive};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTimeError, UNIX_EPOCH};

mod access;
#[cfg(windows)]
mod cloud;
mod file_identity;
mod filter;
mod walk;
use access::EntryAccess;
pub use file_identity::file_identity_sha256;
#[cfg(windows)]
pub use file_identity::{windows_file_summary, windows_id_and_times};
use filter::{contract_path_string, is_excluded_dir, matches_ignored_pattern, path_issue};
pub use filter::{
    normalize_contract_path_text, strip_verbatim_prefix, DiscoveredFileOut, DiscoveryIssue,
    DiscoveryIssueKind, DiscoveryReport, DiscoveryRequest,
};

/// Metadata-only recheck before opening an admitted source's data stream.
pub fn local_candidate_is_readable(path: &Path, root: &Path) -> bool {
    fs::canonicalize(root).is_ok_and(|root| resolved_candidate(path, &root).is_some())
}

fn resolved_candidate(path: &Path, root: &Path) -> Option<PathBuf> {
    if !root.is_absolute()
        || !matches!(
            access::inspect(path),
            Ok(EntryAccess::Local | EntryAccess::LocalCloud)
        )
    {
        return None;
    }
    fs::canonicalize(path)
        .ok()
        .filter(|path| path.starts_with(root))
}

impl DiscoveredFileOut {
    /// 展示字段只有微秒精度，报告时间从发现时保存的纳秒版本还原。
    pub fn modified_utc(&self) -> Option<DateTime<Utc>> {
        let (mtime, _) = source_version_parts(&self.source_version)?;
        let nanos: u128 = mtime.parse().ok()?;
        DateTime::from_timestamp(
            (nanos / 1_000_000_000).try_into().ok()?,
            (nanos % 1_000_000_000) as u32,
        )
    }

    pub fn still_at_discovered_path(&self, resolved_root: &Path) -> bool {
        resolved_candidate(Path::new(&self.path), resolved_root).is_some_and(|actual| {
            self.file_identity == bootstrap_file_identity_from_text(&contract_path_string(&actual))
        })
    }
}

pub fn discover_files_with_diagnostics(request: &DiscoveryRequest) -> io::Result<DiscoveryReport> {
    discover_files_report(request, DiscoveryMode::Strict, |_| Ok(())).map(|(report, _)| report)
}

/// The caller can stop waiting for an in-flight filesystem call. The walk checks
/// this same absolute deadline before starting the next one.
pub fn discover_files_until(
    request: &DiscoveryRequest,
    deadline: Instant,
) -> io::Result<DiscoveryReport> {
    discover_files_report(request, DiscoveryMode::Strict, |_| {
        if Instant::now() >= deadline {
            Err(io::ErrorKind::TimedOut.into())
        } else {
            Ok(())
        }
    })
    .map(|(report, _)| report)
}

/// Return candidates already verified when the deadline expires during traversal.
/// A budget issue marks the report incomplete.
pub fn discover_files_partial_until(
    request: &DiscoveryRequest,
    deadline: Instant,
) -> io::Result<DiscoveryReport> {
    discover_with_root_until(request, deadline).map(|(report, _)| report)
}

pub fn discover_with_root_until(
    request: &DiscoveryRequest,
    deadline: Instant,
) -> io::Result<(DiscoveryReport, PathBuf)> {
    discover_for_scan_until(request, deadline, false)
}

/// Discover cloud file metadata when requested. Only the scheduler may initiate a download.
pub fn discover_for_scan_until(
    request: &DiscoveryRequest,
    deadline: Instant,
    include_cloud: bool,
) -> io::Result<(DiscoveryReport, PathBuf)> {
    discover_files_report(request, DiscoveryMode::Partial { include_cloud }, |path| {
        if Instant::now() >= deadline {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("discovery stopped at {}", path.display()),
            ))
        } else {
            Ok(())
        }
    })
}

#[derive(Clone, Copy)]
enum DiscoveryMode {
    Strict,
    Partial { include_cloud: bool },
}

fn discover_files_report(
    request: &DiscoveryRequest,
    mode: DiscoveryMode,
    check: impl Fn(&Path) -> io::Result<()> + Sync,
) -> io::Result<(DiscoveryReport, PathBuf)> {
    let window = DiscoveryWindow::from_request(request)?;
    let resolved_root = resolve_work_dir(&request.work_dir, &check)?;
    let ignored_patterns = compile_patterns(&request.ignored_patterns)?;
    let excluded_dirs = resolve_excluded_dirs(&request.excluded_dirs, &request.work_dir, &check)?;
    let mut report = DiscoveryReport::default();
    let observer = CandidateObserver {
        root: &resolved_root,
        window,
        check: &check,
        mode,
    };
    #[cfg(windows)]
    let recheck = |path: &Path, report: &mut DiscoveryReport| observer.recheck(path, report);
    #[cfg(windows)]
    let mut batch = walk::RecheckBatch::default();
    let walked = walk::visit_files(
        request,
        &resolved_root,
        &excluded_dirs,
        &ignored_patterns,
        &check,
        &mut report,
        |path, enumerated, access, report| {
            check(&path)?;
            if !enumerated.is_file() {
                return Ok(());
            }
            if access == EntryAccess::CloudUnavailable {
                return observer.observe_placeholder(&path, enumerated, report);
            }
            if observer.window.may_include(enumerated) {
                return observer.observe(&path, None, report);
            }
            #[cfg(windows)]
            {
                if access == EntryAccess::Local {
                    batch.push(path, report, &check, &recheck)
                } else {
                    recheck(&path, report)
                }
            }
            #[cfg(not(windows))]
            Ok(())
        },
    );
    #[cfg(windows)]
    let walked = walked.and_then(|()| batch.flush(&mut report, &check, &recheck));
    if let Err(error) = walked {
        if matches!(mode, DiscoveryMode::Strict) || error.kind() != io::ErrorKind::TimedOut {
            return Err(error);
        }
        report.record_issue(
            DiscoveryIssueKind::Budget,
            &request.work_dir,
            error.to_string(),
        );
    }

    report
        .files
        .sort_by(|left, right| left.path.cmp(&right.path));
    deduplicate_resolved_aliases(&mut report.files, &mut report.issues);
    report.issues.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.kind.cmp(&right.kind))
            .then(left.message.cmp(&right.message))
    });
    Ok((report, resolved_root))
}

// 每轮候选文件共享同一根目录、已验证窗口和时限检查。并行复核只写各自的报告。
struct CandidateObserver<'a, Check> {
    root: &'a Path,
    window: DiscoveryWindow,
    check: &'a Check,
    mode: DiscoveryMode,
}

impl<Check: Fn(&Path) -> io::Result<()>> CandidateObserver<'_, Check> {
    fn observe_placeholder(
        &self,
        path: &Path,
        metadata: &Metadata,
        report: &mut DiscoveryReport,
    ) -> io::Result<()> {
        if !matches!(
            self.mode,
            DiscoveryMode::Partial {
                include_cloud: true
            }
        ) {
            report.record_cloud_unavailable(path);
            return Ok(());
        }
        if self.window.may_include(metadata) {
            self.observe(path, Some(metadata), report)?;
        }
        Ok(())
    }

    fn observe(
        &self,
        path: &Path,
        placeholder: Option<&Metadata>,
        report: &mut DiscoveryReport,
    ) -> io::Result<()> {
        use DiscoveryIssueKind::{AbsolutePath, Canonicalize, ModifiedTime};
        let mut failed = |kind, action: &str, error: io::Error| {
            report.record_issue(kind, path, format!("{action} {}: {error}", path.display()));
            Ok(())
        };
        (self.check)(path)?;
        // 枚举阶段只解析父目录，避免打开文件触发系统下载。准入后另行复核文件身份。
        let resolve = match (placeholder, path.parent(), path.file_name()) {
            (Some(_), Some(parent), Some(name)) => fs::canonicalize(parent).map(|p| p.join(name)),
            _ => fs::canonicalize(path),
        };
        let resolved_path = match resolve {
            Ok(value) => value,
            Err(error) => return failed(Canonicalize, "cannot canonicalize", error),
        };
        if !resolved_path.starts_with(self.root) {
            report.record_issue(
                DiscoveryIssueKind::OutsideRoot,
                path,
                "resolved candidate is outside work_dir".to_string(),
            );
            return Ok(());
        }
        (self.check)(&resolved_path)?;
        let metadata = match placeholder
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| read_candidate_metadata(&resolved_path, path))
        {
            Ok(value) => value,
            Err(issue) => {
                report.issues.push(issue);
                return Ok(());
            }
        };
        if !metadata.is_file() {
            return Ok(());
        }
        let (modified_local, mtime_ns) = match observed_file_time(&metadata) {
            Ok(value) => value,
            Err(error) => return failed(ModifiedTime, "cannot read modified time", error),
        };
        if !self.window.contains(modified_local.to_utc()) {
            return Ok(());
        }

        let size_bytes = metadata.len();
        (self.check)(path)?;
        let discovered_path = match absolute_discovered_path(path) {
            Ok(value) => value,
            Err(error) => {
                return failed(AbsolutePath, "cannot build absolute discovered path", error)
            }
        };
        let resolved_path_text = contract_path_string(&resolved_path);
        let discovered_path_text = contract_path_string(&discovered_path);
        report.files.push(DiscoveredFileOut {
            file_identity: bootstrap_file_identity_from_text(&resolved_path_text),
            path: discovered_path_text,
            extension: lower_extension(&discovered_path),
            modified_at: modified_local
                .naive_local()
                .format("%Y-%m-%dT%H:%M:%S%.6f")
                .to_string(),
            size_bytes,
            source_version: build_source_version(mtime_ns, size_bytes),
        });
        Ok(())
    }

    #[cfg(windows)]
    fn recheck(&self, path: &Path, report: &mut DiscoveryReport) -> io::Result<()> {
        (self.check)(path)?;
        // NTFS can report the old timestamp after a write through another hard link.
        let modified = access::current_write_time(path);
        (self.check)(path)?;
        let in_window = if let Some(modified) = modified {
            self.window.contains(modified)
        } else {
            let actual = read_candidate_metadata(path, path);
            (self.check)(path)?;
            match actual {
                Ok(actual) => self.window.may_include(&actual),
                Err(issue) => {
                    report.issues.push(issue);
                    return Ok(());
                }
            }
        };
        if in_window {
            self.observe(path, None, report)?;
        }
        Ok(())
    }
}

fn read_candidate_metadata(
    resolved_path: &Path,
    display_path: &Path,
) -> Result<Metadata, DiscoveryIssue> {
    #[cfg(windows)]
    let result = access::fresh_metadata(resolved_path);
    #[cfg(not(windows))]
    let result = fs::metadata(resolved_path);
    result.map_err(|error| {
        path_issue(
            DiscoveryIssueKind::Metadata,
            display_path,
            format!("cannot stat {}: {error}", display_path.display()),
        )
    })
}

fn deduplicate_resolved_aliases(
    files: &mut Vec<DiscoveredFileOut>,
    issues: &mut Vec<DiscoveryIssue>,
) {
    let mut chosen_paths = HashMap::with_capacity(files.len());
    files.retain(|file| {
        if let Some(chosen_path) = chosen_paths.get(&file.file_identity) {
            issues.push(DiscoveryIssue {
                kind: DiscoveryIssueKind::Alias,
                path: Some(file.path.clone()),
                message: format!(
                    "alias {} resolves to the same file identity as {chosen_path}",
                    file.path
                ),
            });
            return false;
        }
        chosen_paths.insert(file.file_identity.clone(), file.path.clone());
        true
    });
}

fn resolve_work_dir(
    work_dir: &Path,
    check: &impl Fn(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let missing = || format!("work_dir does not exist: {}", work_dir.display());
    check(work_dir)?;
    let root_access = access::inspect(work_dir).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::new(error.kind(), missing())
        } else {
            error
        }
    })?;
    if !matches!(root_access, EntryAccess::Local | EntryAccess::LocalCloud) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "work_dir is unavailable locally or is a link/unknown reparse point",
        ));
    }
    check(work_dir)?;
    let metadata = fs::metadata(work_dir).map_err(|error| {
        let message = if error.kind() == io::ErrorKind::NotFound {
            missing()
        } else {
            format!(
                "work_dir is not accessible: {}: {error}",
                work_dir.display()
            )
        };
        io::Error::new(error.kind(), message)
    })?;

    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("work_dir is not a directory: {}", work_dir.display()),
        ));
    }

    check(work_dir)?;
    fs::canonicalize(work_dir)
}

fn resolve_excluded_dirs(
    paths: &[PathBuf],
    root: &Path,
    check: &impl Fn(&Path) -> io::Result<()>,
) -> io::Result<Vec<PathBuf>> {
    paths
        .iter()
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| {
            let rooted = root.join(path);
            check(&rooted)?;
            fs::canonicalize(&rooted).or_else(|_| directory_key(&rooted))
        })
        .collect()
}

// 只在遍历开始前解释一次互斥的窗口格式。日期可含最大日，不能靠结束日加一转换。
enum DiscoveryWindow {
    Local(RangeInclusive<NaiveDate>),
    Utc(Range<DateTime<Utc>>),
}

impl DiscoveryWindow {
    fn from_request(request: &DiscoveryRequest) -> io::Result<Self> {
        match (request.window_start_utc, request.window_end_utc) {
            (None, None) if request.start_date <= request.end_date => {
                Ok(Self::Local(request.start_date..=request.end_date))
            }
            (Some(start), Some(end)) if start < end => Ok(Self::Utc(start..end)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid scan window",
            )),
        }
    }

    fn contains(&self, modified: DateTime<Utc>) -> bool {
        match self {
            Self::Local(days) => days.contains(&modified.with_timezone(&Local).date_naive()),
            Self::Utc(times) => times.contains(&modified),
        }
    }

    fn may_include(&self, metadata: &Metadata) -> bool {
        // 枚举时间缺失或无法转换时仍须复核，让最终观测记录具体原因。
        match self {
            Self::Local(days) => observed_file_time(metadata)
                .map(|(modified, _)| days.contains(&modified.date_naive())),
            Self::Utc(times) => metadata
                .modified()
                .map(|modified| times.contains(&DateTime::<Utc>::from(modified))),
        }
        .unwrap_or(true)
    }
}

fn absolute_discovered_path(path: &Path) -> io::Result<Cow<'_, Path>> {
    if path.is_absolute() {
        return Ok(Cow::Borrowed(path));
    }
    Ok(Cow::Owned(std::env::current_dir()?.join(path)))
}

fn bootstrap_file_identity_from_text(resolved_path: &str) -> String {
    format!("bootstrap:{}", resolved_path.to_lowercase())
}

fn compile_patterns(patterns: &[String]) -> io::Result<Vec<Pattern>> {
    patterns
        .iter()
        .map(|pattern| {
            Pattern::new(&pattern.to_lowercase()).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid ignored pattern {pattern}: {error}"),
                )
            })
        })
        .collect()
}

#[cfg(windows)]
fn directory_key(path: &Path) -> io::Result<PathBuf> {
    std::path::absolute(strip_verbatim_prefix(&path.to_string_lossy()).to_lowercase())
}

#[cfg(not(windows))]
fn directory_key(path: &Path) -> io::Result<PathBuf> {
    let mut key = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        if component == std::path::Component::ParentDir {
            key.pop();
        } else {
            key.push(component);
        }
    }
    Ok(key)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedPathFilter {
    extensions: Vec<String>,
    patterns: Vec<Pattern>,
    excluded: Vec<PathBuf>,
    names: HashSet<String>,
}

impl ArchivedPathFilter {
    pub fn new(
        extensions: &[String],
        patterns: &[String],
        excluded: &[PathBuf],
    ) -> io::Result<Self> {
        Ok(Self {
            patterns: compile_patterns(patterns)?,
            extensions: extensions.to_vec(),
            excluded: excluded.to_vec(),
            names: filter::excluded_names(excluded),
        })
    }

    pub fn allows(&self, path: &Path, root: &Path) -> io::Result<bool> {
        if !self.extensions.contains(&lower_extension(path)) {
            return Ok(false);
        }
        if !self.patterns.is_empty()
            && path.components().rev().any(|part| {
                let name = part.as_os_str().to_string_lossy().to_lowercase();
                matches_ignored_pattern(&name, &self.patterns)
            })
        {
            return Ok(false);
        }
        if self.excluded.is_empty() {
            return Ok(true);
        }
        let key = directory_key(path)?;
        let scope = directory_key(root)?;
        if key.parent().is_some_and(|parent| {
            parent
                .strip_prefix(&scope)
                .unwrap_or(parent)
                .iter()
                .any(|part| self.names.contains(&part.to_string_lossy().to_lowercase()))
        }) {
            return Ok(false);
        }
        Ok(!excluded_path(path, root, &key, &self.excluded)?)
    }
}

/// Apply the discovery permission boundary to an already archived path without reading it.
pub fn archived_path_allowed(
    path: &Path,
    root: &Path,
    extensions: &[String],
    patterns: &[String],
    excluded: &[PathBuf],
) -> io::Result<bool> {
    ArchivedPathFilter::new(extensions, patterns, excluded)?.allows(path, root)
}

fn excluded_path(path: &Path, root: &Path, key: &Path, excluded: &[PathBuf]) -> io::Result<bool> {
    let dirs = resolve_excluded_dirs(excluded, root, &|_| Ok(()))?;
    if let Ok(resolved) = fs::canonicalize(path) {
        return Ok(is_excluded_dir(&resolved, &dirs));
    }
    let resolved = missing_path_key(path)?;
    for dir in &dirs {
        if key.starts_with(directory_key(dir)?) || resolved.starts_with(missing_path_key(dir)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

// A deleted path may use a short name or a junction for any surviving ancestor.
// Compare the missing suffix under the same resolved prefix on both sides.
fn missing_path_key(path: &Path) -> io::Result<PathBuf> {
    for ancestor in path.ancestors() {
        if let Ok(prefix) = fs::canonicalize(ancestor) {
            return directory_key(&prefix.join(path.strip_prefix(ancestor).unwrap()));
        }
    }
    directory_key(path)
}

pub fn lower_extension(path: &Path) -> String {
    path.extension()
        .map(|value| format!(".{}", value.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

fn modified_since_epoch(
    metadata: &Metadata,
    before_epoch: impl FnOnce(SystemTimeError) -> io::Error,
) -> io::Result<Duration> {
    metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(before_epoch)
}

fn observed_file_time(metadata: &Metadata) -> io::Result<(DateTime<Local>, u128)> {
    let duration = modified_since_epoch(metadata, |error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("modified time is before unix epoch: {error}"),
        )
    })?;
    let modified = Local
        .timestamp_opt(duration.as_secs() as i64, duration.subsec_nanos())
        .single()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ambiguous local timestamp"))?;
    Ok((modified, duration.as_nanos()))
}

pub fn source_version_from_metadata(metadata: &Metadata) -> io::Result<String> {
    Ok(build_source_version(
        modified_since_epoch(metadata, io::Error::other)?.as_nanos(),
        metadata.len(),
    ))
}

const MTIME_PREFIX: &str = "mtime_ns=";
const SIZE_SEPARATOR: &str = ":size=";

pub fn build_source_version(mtime_ns: u128, size_bytes: u64) -> String {
    format!("{MTIME_PREFIX}{mtime_ns}{SIZE_SEPARATOR}{size_bytes}")
}

// 历史帧只约束数字语法，不限制位宽。需要数值的调用方再做范围校验。
pub(crate) fn source_version_parts(value: &str) -> Option<(&str, &str)> {
    let (mtime, size) = value
        .strip_prefix(MTIME_PREFIX)?
        .split_once(SIZE_SEPARATOR)?;
    let digits = |field: &str| !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit());
    (digits(mtime) && digits(size)).then_some((mtime, size))
}

#[cfg(test)]
mod tests;
