use crate::{
    config::Retention,
    infra::{
        fs::{file_sha256, read_bounded_bytes, reject_redirects},
        json::{digest, valid_run_id},
        locking::ReportLock,
    },
    processing_cache::ProcessingSession,
    snapshots::{SnapshotRef, SnapshotStore},
    store::{
        queries::{
            all_metadata, clear_run_snapshot_and_calls, current_referenced_run_ids,
            is_personal_run_meta, open_job_call_run_ids, retention_runs,
        },
        RunRecord, RunStatus, Store,
    },
    types::{parse_snapshot_filename, RunPhase},
    ReportError,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    time::Duration,
};
#[derive(Debug, Default, Serialize)]
pub struct RetentionResult {
    pub deleted_files: usize,
    pub reclaimed_bytes: u64,
    pub deleted_runs: usize,
    pub preserved_runs: usize,
    pub planned_files: usize,
    pub dry_run: bool,
}

pub struct RetentionInputs<'a> {
    pub(crate) policy: &'a Retention,
    pub(crate) scope_id: &'a str,
    pub(crate) store: &'a Store,
    pub(crate) snapshots: &'a SnapshotStore,
    pub(crate) processing: Option<&'a ProcessingSession>,
}

struct Candidate {
    run_id: String,
    files: Vec<(PathBuf, u64, String)>,
    delete_run: bool,
}

fn collect_run_ids(value: &Value, into: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(id) = map.get("run_id").and_then(Value::as_str) {
                into.insert(id.to_owned());
            }
            for child in map.values() {
                collect_run_ids(child, into);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_run_ids(child, into);
            }
        }
        _ => {}
    }
}

fn protect_snapshot_links(
    snapshots: &SnapshotStore,
    run: &RunRecord,
    protected: &mut BTreeSet<String>,
) {
    let (Some(path), Some(sha256)) = (&run.snapshot_path, &run.snapshot_sha256) else {
        return;
    };
    let reference = SnapshotRef {
        path: path.clone(),
        sha256: sha256.clone(),
    };
    let Ok(input) = snapshots.read(&reference) else {
        // Without a readable input the owner and its generation must be kept.
        protected.insert(run.run_id.clone());
        return;
    };
    // Other run_id fields may just describe the input itself.
    for field in ["recovery_inputs", "reused_calls", "prior_calls"] {
        if let Some(value) = input.get(field) {
            collect_run_ids(value, protected);
        }
    }
}

fn retained_job_runs(
    conn: &rusqlite::Connection,
    metadata: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>, ReportError> {
    let mut retained_calls = BTreeSet::new();
    let mut oldest_open_job = i64::MAX;
    for (key, text) in metadata {
        if key.starts_with("job_budget_revision:") || key.starts_with("job_calls_revision:") {
            let value: Value = serde_json::from_str(text)?;
            retained_calls.extend(
                value["revision"]["retained_call_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_i64),
            );
        } else if let Some(job) = key.strip_prefix("backfill_budget:") {
            if !metadata.contains_key(&format!("backfill_complete:{job}")) {
                let value: Value = serde_json::from_str(text)?;
                let baseline = value["baseline_call_id"].as_i64().ok_or_else(|| {
                    ReportError::new("RETENTION_BUDGET_INVALID", "补跑消耗起点无效")
                })?;
                oldest_open_job = oldest_open_job.min(baseline);
            }
        }
    }
    open_job_call_run_ids(conn, oldest_open_job, &retained_calls)
}

// Historical protection applies to every run kind, including coverage candidates.
fn protected_by_run_state(run: &RunRecord) -> bool {
    run.status == RunStatus::Running
        || run
            .regeneration_reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with("coverage_candidate:"))
        || matches!(
            run.phase,
            RunPhase::Prepared | RunPhase::Generating | RunPhase::DbCommitted
        ) && run.status != RunStatus::Succeeded
            && run.error_code.as_deref() != Some("RUN_SUPERSEDED")
}

fn collect_protected_runs(
    snapshots: &SnapshotStore,
    conn: &rusqlite::Connection,
    runs: &[RunRecord],
    metadata: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>, ReportError> {
    let mut protected = retained_job_runs(conn, metadata)?;
    for run in runs {
        if protected_by_run_state(run) {
            protected.insert(run.run_id.clone());
        }
        if !is_personal_run_meta(metadata, &run.run_id) {
            protect_snapshot_links(snapshots, run, &mut protected);
        }
    }
    // A later snapshot can refer back to any earlier run. Expand generations only after scanning all links.
    let generations: BTreeSet<_> = runs
        .iter()
        .filter(|r| protected.contains(&r.run_id))
        .map(|r| r.generation_id.as_str())
        .collect();
    protected.extend(
        runs.iter()
            .filter(|r| generations.contains(r.generation_id.as_str()))
            .map(|r| r.run_id.clone()),
    );
    Ok(protected)
}

fn collect_candidates(
    inputs: &RetentionInputs<'_>,
    runs: Vec<RunRecord>,
    current: &BTreeSet<String>,
    protected: &BTreeSet<String>,
    metadata: &BTreeMap<String, String>,
    now: DateTime<Utc>,
    result: &mut RetentionResult,
) -> Result<Vec<Candidate>, ReportError> {
    let file_cutoff =
        now - chrono::Duration::days(inputs.policy.input_snapshot_days.min(365000) as i64);
    let run_cutoff =
        now - chrono::Duration::days(inputs.policy.terminal_run_days.min(365000) as i64);
    let mut candidates = Vec::new();
    for run in runs {
        if is_personal_run_meta(metadata, &run.run_id) {
            result.preserved_runs += 1;
            continue;
        }
        let Some(finished) = run
            .finished_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        else {
            continue;
        };
        if protected.contains(&run.run_id) || finished >= file_cutoff {
            result.preserved_runs += 1;
            continue;
        }
        if !valid_run_id(&run.run_id) {
            return Err(ReportError::new(
                "RETENTION_RUN_PATH_INVALID",
                "运行目录身份无效",
            ));
        }
        let directory = inputs.snapshots.root.join(&run.run_id);
        reject_redirects(&directory, "RETENTION_PATH_REDIRECTED")?;
        let mut files = Vec::new();
        let mut preserve = false;
        if directory.exists() {
            for entry in fs::read_dir(&directory)? {
                let entry = entry?;
                let path = entry.path();
                reject_redirects(&path, "RETENTION_PATH_REDIRECTED")?;
                if !entry.file_type()?.is_file() {
                    preserve = true;
                    break;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some((_, expected)) = parse_snapshot_filename(&name) else {
                    preserve = true;
                    break;
                };
                let bytes = read_bounded_bytes(
                    &path,
                    8 * 1024 * 1024,
                    "MAINTENANCE_PATH_REDIRECTED",
                    "MAINTENANCE_FILE_LIMIT",
                )?;
                if digest(&bytes) != expected {
                    preserve = true;
                    break;
                }
                files.push((path, bytes.len() as u64, expected.to_owned()));
            }
        }
        if preserve {
            result.preserved_runs += 1;
            continue;
        }
        result.planned_files += files.len();
        candidates.push(Candidate {
            run_id: run.run_id.clone(),
            files,
            delete_run: finished < run_cutoff && !current.contains(&run.run_id),
        });
    }
    Ok(candidates)
}

fn execute_candidates(
    inputs: &RetentionInputs<'_>,
    candidates: Vec<Candidate>,
    now: DateTime<Utc>,
    result: &mut RetentionResult,
) -> Result<(), ReportError> {
    if let Some(session) = inputs.processing {
        session.prune_snapshots()?;
        inputs
            .store
            .compact_personal(now, &session.snapshots_dir())?;
    }
    for candidate in candidates {
        for (path, size, hash) in &candidate.files {
            if file_sha256(path, "RETENTION_PATH_REDIRECTED")? != *hash {
                return Err(ReportError::new(
                    "RETENTION_FILE_CHANGED",
                    "清理前文件已被修改",
                ));
            }
            fs::remove_file(path)?;
            result.deleted_files += 1;
            result.reclaimed_bytes += size;
        }
        let directory = inputs.snapshots.root.join(&candidate.run_id);
        if directory.exists() && fs::read_dir(&directory)?.next().is_none() {
            fs::remove_dir(&directory)?;
        }
        let mut conn = inputs.store.connection()?;
        if clear_run_snapshot_and_calls(&mut conn, &candidate.run_id, candidate.delete_run)? {
            result.deleted_runs += 1;
        }
    }
    Ok(())
}

/// Operates only on known, expired snapshot files. All path/hash checks precede deletion.
pub fn cleanup<T>(
    source: &T,
    now: DateTime<Utc>,
    execute: bool,
) -> Result<RetentionResult, ReportError>
where
    for<'a> RetentionInputs<'a>: From<&'a T>,
{
    let inputs = RetentionInputs::from(source);
    let _lock = ReportLock::acquire(&inputs.store.path, inputs.scope_id, Duration::from_secs(5))?;
    reject_redirects(&inputs.snapshots.root, "RETENTION_PATH_REDIRECTED")?;
    let conn = inputs.store.connection()?;
    let runs = retention_runs(&conn, None)?;
    let current = current_referenced_run_ids(&conn, &runs)?;
    let metadata = all_metadata(&conn)?;
    let protected = collect_protected_runs(inputs.snapshots, &conn, &runs, &metadata)?;
    drop(conn);
    let mut result = RetentionResult {
        dry_run: !execute,
        ..Default::default()
    };
    let candidates = collect_candidates(
        &inputs,
        runs,
        &current,
        &protected,
        &metadata,
        now,
        &mut result,
    )?;
    if execute {
        execute_candidates(&inputs, candidates, now, &mut result)?;
    }
    Ok(result)
}
