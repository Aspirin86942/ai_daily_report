use crate::{
    infra::{
        fs::{
            normalized_path, optional_file_sha256, reject_redirects, temporary_file,
            write_immutable_file, write_synced,
        },
        json::{digest, needs_canonical_encoding, ordinary_json, read_frozen_report_json},
    },
    reports::personal::PersonalReport,
    store::{RunRecord, Store},
    types::{parse_date, RunPhase},
    ReportError,
};
use chrono::{DateTime, Utc};
use std::{
    fs,
    path::{Path, PathBuf},
};

const OUTPUT_PATH_REDIRECTED: &str = "OUTPUT_PATH_REDIRECTED";

pub struct Publisher<'a> {
    pub root: PathBuf,
    pub store: &'a Store,
}

fn output_hash(path: &Path) -> Result<Option<String>, ReportError> {
    optional_file_sha256(path, OUTPUT_PATH_REDIRECTED)
}

fn attached_report(
    report_json: &str,
    validate_detailed: impl FnOnce(&PersonalReport) -> Result<(), ReportError>,
) -> Result<Option<PersonalReport>, ReportError> {
    // v6 只有 coverage_limits 使用动态 JSON。特殊数字、转义键和旧格式仍走无损读取。
    let direct = (report_json.starts_with('{') && ordinary_json(report_json))
        .then(|| serde_json::from_str::<PersonalReport>(report_json).ok())
        .flatten()
        .filter(|r| {
            r.schema_version == 6
                && r.sources
                    .iter()
                    .all(|s| !needs_canonical_encoding(&s.coverage_limits))
        });
    let report = if let Some(report) = direct {
        report
    } else {
        let value = read_frozen_report_json(report_json)?;
        if value["evidence_attachment"].is_null() && value["schema_version"] != 6 {
            return Ok(None);
        }
        serde_json::from_value(value)?
    };
    if report.schema_version == 6 {
        validate_detailed(&report)?;
    } else {
        report.validate_saved()?;
    }
    Ok(Some(report))
}

pub(crate) fn verify_attachment(target: &Path, report_json: &str) -> Result<(), ReportError> {
    if let Some(report) = attached_report(report_json, |report| {
        reject_redirects(target, OUTPUT_PATH_REDIRECTED)?;
        report.validate_output_size(fs::metadata(target)?.len())?;
        report.validate_output(&fs::read_to_string(target)?)
    })? {
        let Some(evidence) = report.evidence_attachment else {
            return Ok(());
        };
        let path = target
            .parent()
            .ok_or_else(|| ReportError::new("OUTPUT_PATH_INVALID", "日报路径缺少目录"))?
            .join(evidence.link(&report.date));
        verify_attachment_file(&path, &evidence.sha256)?;
    }
    Ok(())
}

fn validate_staged_attachment(
    run: &RunRecord,
    markdown: &str,
    config: Option<&crate::config::AppConfig>,
) -> Result<Option<PersonalReport>, ReportError> {
    attached_report(run.report_json.as_deref().unwrap_or("{}"), |report| {
        report.validate_output(markdown)?;
        if run.phase == RunPhase::DbCommitted {
            crate::evidence::require_permission(config, report.sources.iter())?;
        }
        Ok(())
    })
}

fn verify_attachment_file(path: &Path, expected: &str) -> Result<(), ReportError> {
    if output_hash(path)?.as_deref() != Some(expected) {
        return Err(ReportError::new(
            "REPORT_EVIDENCE_MISMATCH",
            "依据附件缺失或内容已改变",
        ));
    }
    Ok(())
}

fn plain_path(path: &Path) -> Result<PathBuf, ReportError> {
    let absolute = std::path::absolute(path)?;
    #[cfg(windows)]
    if absolute.to_str().is_none() {
        return Err(ReportError::new(
            "OUTPUT_PATH_INVALID",
            "报告路径不是有效文字",
        ));
    }
    Ok(normalized_path(&absolute))
}

pub(crate) fn daily_report_path(reports_dir: &Path, date: &str) -> Result<PathBuf, ReportError> {
    parse_date(date)?;
    Ok(reports_dir.join(&date[..7]).join(format!("{date}.md")))
}

impl<'a> Publisher<'a> {
    pub fn new(root: &Path, store: &'a Store) -> Result<Self, ReportError> {
        reject_redirects(root, OUTPUT_PATH_REDIRECTED)?;
        fs::create_dir_all(root)?;
        Ok(Self {
            root: plain_path(&fs::canonicalize(root)?)?,
            store,
        })
    }

    pub fn output_path(&self, date: &str) -> Result<PathBuf, ReportError> {
        daily_report_path(&self.root, date)
    }

    pub fn period_path(
        &self,
        kind: &str,
        report: &serde_json::Value,
    ) -> Result<PathBuf, ReportError> {
        let label = crate::reports::period::validate_identity(kind, report)?;
        Ok(self.legacy_path(kind, &label))
    }

    fn legacy_path(&self, kind: &str, label: &str) -> PathBuf {
        self.root.join(kind).join(format!("{label}.md"))
    }

    fn check(&self, path: &Path) -> Result<(), ReportError> {
        if !plain_path(path)?.starts_with(&self.root) {
            return Err(ReportError::new(
                "OUTPUT_PATH_INVALID",
                "报告路径超出输出目录",
            ));
        }
        reject_redirects(path, OUTPUT_PATH_REDIRECTED)
    }

    fn conflict(&self, run: &RunRecord, body: &[u8]) -> Result<(), ReportError> {
        let path = self
            .root
            .join("conflicts")
            .join(format!("{}.{}.md", run.target_date, run.run_id));
        self.check(&path)?;
        let verify = || {
            if output_hash(&path)? != run.expected_sha256 {
                return Err(ReportError::new(
                    "OUTPUT_CONFLICT_COPY_MODIFIED",
                    "已保存的冲突副本发生修改",
                ));
            }
            Ok(())
        };
        if path.exists() {
            return verify();
        }
        write_immutable_file(&path, body, OUTPUT_PATH_REDIRECTED, temporary_file, |_| {
            verify()
        })
        .map(|_| ())
    }

    fn publish_attachment(
        &self,
        report: &PersonalReport,
        target: &Path,
    ) -> Result<(), ReportError> {
        let Some(evidence) = &report.evidence_attachment else {
            return Ok(());
        };
        let path = target.parent().unwrap().join(evidence.link(&report.date));
        self.check(&path)?;
        if let Some(hash) = output_hash(&path)? {
            if hash == evidence.sha256 {
                return Ok(());
            }
            return Err(ReportError::new(
                "REPORT_EVIDENCE_CONFLICT",
                "已有依据附件被修改，保留原文件",
            ));
        }
        write_immutable_file(
            &path,
            evidence.markdown.as_bytes(),
            OUTPUT_PATH_REDIRECTED,
            temporary_file,
            |_| Ok(()),
        )?;
        verify_attachment_file(&path, &evidence.sha256)
    }

    pub fn publish(&self, run_id: &str, now: DateTime<Utc>) -> Result<PathBuf, ReportError> {
        self.publish_record(&self.store.get(run_id)?, now, None, false)
    }

    pub fn publish_with_config(
        &self,
        run_id: &str,
        now: DateTime<Utc>,
        config: &crate::config::AppConfig,
    ) -> Result<PathBuf, ReportError> {
        self.publish_record(&self.store.get(run_id)?, now, Some(config), false)
    }

    pub(crate) fn publish_record(
        &self,
        run: &RunRecord,
        now: DateTime<Utc>,
        config: Option<&crate::config::AppConfig>,
        require_installed: bool,
    ) -> Result<PathBuf, ReportError> {
        run.check_publication_conflict()?;
        let staged = run.phase == RunPhase::DbCommitted;
        let markdown = run
            .markdown
            .as_deref()
            .filter(|body| !body.is_empty() && (staged || run.phase == RunPhase::Published))
            .ok_or_else(|| ReportError::new("REPORT_NOT_STAGED", "报告正文尚未提交数据库"))?;
        let body = markdown.as_bytes();
        let expected = digest(body);
        let (target, period_label) = self.resolve_target_and_verify_staged(run, &expected)?;
        let report = match period_label {
            Some(_) => None,
            None => validate_staged_attachment(run, markdown, config)?,
        };
        let existing = output_hash(&target)?;
        let already_written = existing == run.expected_sha256;
        let changed = || ReportError::new("OUTPUT_CONFLICT", "恢复期间已安装的日报正文发生变化");
        if require_installed && !already_written {
            return Err(changed());
        }
        if !already_written && existing.is_some() && !(staged && existing == run.previous_sha256) {
            self.conflict(run, body)?;
            return Err(ReportError::new(
                "OUTPUT_CONFLICT",
                "已有报告被外部修改，候选正文已保存到冲突目录",
            ));
        }
        // Publish the attachment first; a visible summary must have usable evidence.
        if let Some(personal) = &report {
            self.publish_attachment(personal, &target)?;
        }
        if !already_written {
            self.write_summary(run, &target, body, existing, now)?;
        }
        if staged {
            if already_written && output_hash(&target)? != run.expected_sha256 {
                return Err(changed());
            }
            self.store.confirm_publication(
                &run.run_id,
                &expected,
                now,
                Some(run),
                report.as_ref(),
            )?;
        }
        Ok(target)
    }

    fn resolve_target_and_verify_staged(
        &self,
        run: &RunRecord,
        expected: &str,
    ) -> Result<(PathBuf, Option<String>), ReportError> {
        let period_label = if matches!(run.run_kind.as_str(), "weekly" | "monthly") {
            let raw = run
                .report_json
                .as_deref()
                .ok_or_else(|| ReportError::new("REPORT_NOT_STAGED", "周月报正文缺失"))?;
            let report = read_frozen_report_json(raw)?;
            Some(crate::reports::period::validate_identity(
                &run.run_kind,
                &report,
            )?)
        } else {
            None
        };
        let target = match &period_label {
            Some(label) => self.legacy_path(&run.run_kind, label),
            None => self.output_path(&run.target_date)?,
        };
        self.check(&target)?;
        if run
            .output_path
            .as_deref()
            .map(Path::new)
            .map(plain_path)
            .transpose()?
            .as_ref()
            != Some(&target)
        {
            return Err(ReportError::new(
                "OUTPUT_LOCATION_CHANGED",
                "报告目录与已提交记录不一致",
            ));
        }
        if run.expected_sha256.as_deref() != Some(expected) {
            return Err(ReportError::new(
                "STAGED_REPORT_HASH_MISMATCH",
                "已提交报告正文的哈希不符",
            ));
        }
        let current = self
            .store
            .publication_pointer(run, period_label.as_deref())?;
        let expected_current = if run.phase == RunPhase::DbCommitted {
            run.previous_run_id.as_deref()
        } else {
            Some(run.run_id.as_str())
        };
        if current.as_deref() != expected_current {
            return Err(ReportError::new(
                "PUBLICATION_VERSION_CHANGED",
                "正式报告版本已经变化",
            ));
        }
        Ok((target, period_label))
    }

    fn write_summary(
        &self,
        run: &RunRecord,
        target: &Path,
        body: &[u8],
        existing: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        let run_id = &run.run_id;
        let directory = target.parent().unwrap();
        fs::create_dir_all(directory)?;
        self.check(target)?;
        let mut temporary = temporary_file(directory)?;
        write_synced(temporary.as_file_mut(), body)?;
        let temporary = temporary.into_temp_path();
        if output_hash(target)? != existing {
            self.conflict(run, body)?;
            return Err(ReportError::new("OUTPUT_CONFLICT", "发布期间发现外部修改"));
        }
        if existing.is_none() {
            if let Err(error) = fs::hard_link(&temporary, target) {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    self.conflict(run, body)?;
                    return Err(ReportError::new(
                        "OUTPUT_CONFLICT",
                        "发布期间出现新的报告文件",
                    ));
                }
                return Err(error.into());
            }
        } else {
            let directory = self.root.join("conflicts");
            self.check(&directory)?;
            fs::create_dir_all(&directory)?;
            let backup = tempfile::Builder::new()
                .prefix(&format!("{}.{}.", run.target_date, run_id))
                .suffix(".replaced.md")
                .tempfile_in(&directory)?
                .into_temp_path()
                .keep()
                .map_err(|_| ReportError::new("OUTPUT_BACKUP_FAILED", "无法预留替换备份"))?;
            // This empty file was created above solely to reserve a unique name.
            fs::remove_file(&backup)?;
            replace_with_backup(target, &temporary, &backup)?;
            if output_hash(&backup)? != existing {
                self.conflict(run, body)?;
                self.store
                    .fail(run_id, "OUTPUT_CONFLICT_CAPTURED", false, now)?;
                return Err(ReportError::new(
                    "OUTPUT_CONFLICT_CAPTURED",
                    "替换期间的外部修改已保留到备份",
                ));
            }
        }
        if output_hash(target)? != run.expected_sha256 {
            self.conflict(run, body)?;
            return Err(ReportError::new("OUTPUT_CONFLICT", "发布后文件哈希不符"));
        }
        Ok(())
    }
}

#[cfg(windows)]
fn replace_with_backup(target: &Path, candidate: &Path, backup: &Path) -> Result<(), ReportError> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let (target, candidate, backup) = (wide(target), wide(candidate), wide(backup));
    let replaced = unsafe {
        windows_sys::Win32::Storage::FileSystem::ReplaceFileW(
            target.as_ptr(),
            candidate.as_ptr(),
            backup.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if replaced == 0 {
        return Err(ReportError::new(
            "OUTPUT_REPLACE_FAILED",
            "报告替换失败，数据库正文仍可恢复",
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_with_backup(target: &Path, candidate: &Path, backup: &Path) -> Result<(), ReportError> {
    fs::hard_link(target, backup)?;
    fs::rename(candidate, target)?;
    Ok(())
}
