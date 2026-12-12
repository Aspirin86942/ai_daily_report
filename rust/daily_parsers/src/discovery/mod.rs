use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use glob::Pattern;
use std::collections::BTreeMap;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTimeError, UNIX_EPOCH};

mod access;
mod file_identity;
mod filter;
mod walk;
use access::EntryAccess;
pub use file_identity::file_identity_sha256;
use filter::{contract_path_string, is_excluded_dir, matches_ignored_pattern, path_issue};
pub use filter::{
    normalize_contract_path_text, strip_verbatim_prefix, DiscoveredFileOut, DiscoveryIssue,
    DiscoveryIssueKind, DiscoveryReport, DiscoveryRequest,
};

/// Metadata-only recheck before opening an admitted source's data stream.
pub fn local_candidate_is_readable(path: &Path, root: &Path) -> bool {
    matches!(
        access::inspect(path),
        Ok(EntryAccess::Local | EntryAccess::LocalCloud)
    ) && fs::canonicalize(root)
        .ok()
        .zip(fs::canonicalize(path).ok())
        .is_some_and(|(root, path)| path.starts_with(root))
}

pub fn discover_files_with_diagnostics(request: &DiscoveryRequest) -> io::Result<DiscoveryReport> {
    discover_files_report(request, false, |_| Ok(()))
}

/// The caller can stop waiting for an in-flight filesystem call. The walk checks
/// this same absolute deadline before starting the next one.
pub fn discover_files_until(
    request: &DiscoveryRequest,
    deadline: Instant,
) -> io::Result<DiscoveryReport> {
    discover_files_report(request, false, |_| {
        if Instant::now() >= deadline {
            Err(io::ErrorKind::TimedOut.into())
        } else {
            Ok(())
        }
    })
}

/// Return candidates already verified when the deadline expires during traversal.
/// A budget issue marks the report incomplete.
pub fn discover_files_partial_until(
    request: &DiscoveryRequest,
    deadline: Instant,
) -> io::Result<DiscoveryReport> {
    discover_files_report(request, true, |path| {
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

fn discover_files_report(
    request: &DiscoveryRequest,
    keep_partial: bool,
    check: impl Fn(&Path) -> io::Result<()> + Sync,
) -> io::Result<DiscoveryReport> {
    validate_window(request)?;
    check(&request.work_dir)?;
    let root_access = access::inspect(&request.work_dir).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::new(
                error.kind(),
                format!("work_dir does not exist: {}", request.work_dir.display()),
            )
        } else {
            error
        }
    })?;
    match root_access {
        EntryAccess::Local | EntryAccess::LocalCloud => {}
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "work_dir is unavailable locally or is a link/unknown reparse point",
            ))
        }
    }
    check(&request.work_dir)?;
    validate_work_dir(&request.work_dir)?;
    check(&request.work_dir)?;
    let resolved_root = fs::canonicalize(&request.work_dir)?;

    let ignored_patterns = compile_patterns(&request.ignored_patterns)?;
    let excluded_dirs = resolve_excluded_dirs(&request.excluded_dirs, &request.work_dir, &check)?;
    let mut report = DiscoveryReport::default();
    let observe = |path: &Path, report: &mut DiscoveryReport| -> io::Result<()> {
        check(path)?;
        let resolved_path = match fs::canonicalize(path) {
            Ok(value) => value,
            Err(error) => {
                report.record_issue(
                    DiscoveryIssueKind::Canonicalize,
                    path,
                    format!("cannot canonicalize {}: {error}", path.display(),),
                );
                return Ok(());
            }
        };
        if !resolved_path.starts_with(&resolved_root) {
            report.record_issue(
                DiscoveryIssueKind::OutsideRoot,
                path,
                "resolved candidate is outside work_dir".to_string(),
            );
            return Ok(());
        }
        check(&resolved_path)?;
        let metadata = match read_candidate_metadata(&resolved_path, path) {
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
            Err(error) => {
                report.record_issue(
                    DiscoveryIssueKind::ModifiedTime,
                    path,
                    format!("cannot read modified time {}: {error}", path.display(),),
                );
                return Ok(());
            }
        };
        if !time_in_window(modified_local.to_utc(), request) {
            return Ok(());
        }

        let size_bytes = metadata.len();
        check(path)?;
        let discovered_path = match absolute_discovered_path(path) {
            Ok(value) => value,
            Err(error) => {
                report.record_issue(
                    DiscoveryIssueKind::AbsolutePath,
                    path,
                    format!(
                        "cannot build absolute discovered path {}: {error}",
                        path.display()
                    ),
                );
                return Ok(());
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
    };
    #[cfg(windows)]
    let recheck = |path: &Path, report: &mut DiscoveryReport| -> io::Result<()> {
        check(path)?;
        // NTFS can report the old timestamp after a write through another hard link.
        let modified = access::current_write_time(path);
        check(path)?;
        let in_window = if let Some(modified) = modified {
            time_in_window(modified, request)
        } else {
            let actual = read_candidate_metadata(path, path);
            check(path)?;
            match actual {
                Ok(actual) => !matches!(metadata_in_window(&actual, request), Ok(false)),
                Err(issue) => {
                    report.issues.push(issue);
                    return Ok(());
                }
            }
        };
        if in_window {
            observe(path, report)?;
        }
        Ok(())
    };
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
            #[cfg(not(windows))]
            let _ = access;
            check(&path)?;
            if !enumerated.is_file() {
                return Ok(());
            }
            if !matches!(metadata_in_window(enumerated, request), Ok(false)) {
                return observe(&path, report);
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
        if !keep_partial || error.kind() != io::ErrorKind::TimedOut {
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
    Ok(report)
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
    let mut chosen_paths = BTreeMap::new();
    let mut unique_files = Vec::with_capacity(files.len());
    for file in std::mem::take(files) {
        if let Some(chosen_path) = chosen_paths.get(&file.file_identity) {
            issues.push(DiscoveryIssue {
                kind: DiscoveryIssueKind::Alias,
                path: Some(file.path.clone()),
                message: format!(
                    "alias {} resolves to the same file identity as {chosen_path}",
                    file.path
                ),
            });
            continue;
        }
        chosen_paths.insert(file.file_identity.clone(), file.path.clone());
        unique_files.push(file);
    }
    *files = unique_files;
}

fn validate_work_dir(work_dir: &Path) -> io::Result<()> {
    let metadata = fs::metadata(work_dir).map_err(|error| {
        let message = if error.kind() == io::ErrorKind::NotFound {
            format!("work_dir does not exist: {}", work_dir.display())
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

    Ok(())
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
            Ok(fs::canonicalize(&rooted).unwrap_or(rooted))
        })
        .collect()
}

fn is_within_date_range(
    modified_at: chrono::NaiveDateTime,
    start_date: NaiveDate,
    end_date: NaiveDate,
) -> io::Result<bool> {
    Ok(modified_at.date() >= start_date && modified_at.date() <= end_date)
}

fn validate_window(request: &DiscoveryRequest) -> io::Result<()> {
    match (request.window_start_utc, request.window_end_utc) {
        (None, None) if request.start_date <= request.end_date => Ok(()),
        (Some(start), Some(end)) if start < end => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid scan window",
        )),
    }
}

fn metadata_in_window(metadata: &Metadata, request: &DiscoveryRequest) -> io::Result<bool> {
    if let (Some(start), Some(end)) = (request.window_start_utc, request.window_end_utc) {
        let modified = DateTime::<Utc>::from(metadata.modified()?);
        Ok(modified >= start && modified < end)
    } else {
        is_within_date_range(
            observed_file_time(metadata)?.0.naive_local(),
            request.start_date,
            request.end_date,
        )
    }
}

fn time_in_window(modified: DateTime<Utc>, request: &DiscoveryRequest) -> bool {
    if let (Some(start), Some(end)) = (request.window_start_utc, request.window_end_utc) {
        modified >= start && modified < end
    } else {
        let date = modified.with_timezone(&Local).date_naive();
        request.start_date <= date && date <= request.end_date
    }
}

fn absolute_discovered_path(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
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

/// Apply the discovery permission boundary to an already archived path without reading it.
pub fn archived_path_allowed(
    path: &Path,
    root: &Path,
    extensions: &[String],
    patterns: &[String],
    excluded: &[PathBuf],
) -> io::Result<bool> {
    let patterns = compile_patterns(patterns)?;
    let excluded_dirs = resolve_excluded_dirs(excluded, root, &|_| Ok(()))?;
    let extension = lower_extension(path);
    let excluded_name = excluded
        .iter()
        .filter(|p| p.components().count() == 1)
        .any(|p| {
            path.components().any(|part| {
                part.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&p.to_string_lossy())
            })
        });
    Ok(extensions.contains(&extension)
        && !excluded_name
        && !is_excluded_dir(path, &excluded_dirs)
        && !path.components().any(|part| {
            matches_ignored_pattern(
                &part.as_os_str().to_string_lossy().to_lowercase(),
                &patterns,
            )
        }))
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

pub fn build_source_version(mtime_ns: u128, size_bytes: u64) -> String {
    format!("mtime_ns={mtime_ns}:size={size_bytes}")
}

#[cfg(test)]
mod tests;
