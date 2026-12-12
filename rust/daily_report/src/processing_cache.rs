//! One OS lock and one shared reservation pool for every personal processing writer.
use crate::{
    infra::{
        fs::{
            normalized_path, optional_file_sha256, reject_redirects, temporary_file,
            write_immutable_file, write_synced, ImmutableInstall,
        },
        locking::{is_lock_filename, ReportLock},
    },
    types::{parse_snapshot_filename, DAILY_CACHE_DIR},
    ReportError,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const MAX_BYTES: u64 = 1024 * 1024 * 1024;
pub const CONTROL_BYTES: u64 = 72 * 1024 * 1024;
pub const MAX_INPUT_BYTES: u64 = 50 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
pub const RETENTION_DAYS: i64 = 7;
pub const SNAPSHOTS_SUBDIR: &str = "snapshots";
const STAGE_PREFIX: &str = ".tmp";
const STAGE_RANDOM_CHARS: usize = 6;

pub fn snapshots_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(DAILY_CACHE_DIR).join(SNAPSHOTS_SUBDIR)
}

pub fn acquire_lock(daily_cache_root: &Path, wait: Duration) -> Result<ReportLock, ReportError> {
    ReportLock::acquire(&daily_cache_root.join("processing"), "personal", wait)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    created: DateTime<Utc>,
    pending: bool,
}

struct State {
    used: u64,
    reserved: u64,
    reserved_ledger: usize,
    entries: BTreeMap<String, Entry>,
}

pub struct CacheQuota {
    pub root: PathBuf,
    canonical_root: PathBuf,
    max_bytes: u64,
    control_bytes: u64,
    now: DateTime<Utc>,
    deadline: Instant,
    state: Mutex<State>,
}

pub struct ProcessingSession {
    pub quota: Arc<CacheQuota>,
    _lock: ReportLock,
}

impl ProcessingSession {
    pub fn acquire(
        data_dir: &Path,
        now: DateTime<Utc>,
        deadline: Instant,
    ) -> Result<Self, ReportError> {
        Self::at(
            &data_dir.join(DAILY_CACHE_DIR),
            now,
            deadline,
            MAX_BYTES,
            CONTROL_BYTES,
            // Concurrent report commands share this lock; waiting uses the run budget.
            // Waiting still consumes the caller's original application budget.
            Duration::from_secs(120),
        )
    }

    pub fn at(
        root: &Path,
        now: DateTime<Utc>,
        deadline: Instant,
        max_bytes: u64,
        control_bytes: u64,
        wait: Duration,
    ) -> Result<Self, ReportError> {
        check_deadline(deadline)?;
        reject_redirects(root, "PROCESSING_PATH_REDIRECTED")?;
        let lock = acquire_lock(
            root,
            wait.min(deadline.saturating_duration_since(Instant::now())),
        )?;
        let quota = CacheQuota::open(root, now, deadline, max_bytes, control_bytes)?;
        Ok(Self {
            quota: Arc::new(quota),
            _lock: lock,
        })
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.quota.root.join(SNAPSHOTS_SUBDIR)
    }

    pub fn prune_snapshots(&self) -> Result<(), ReportError> {
        let snapshots = self.snapshots_dir();
        let mut state = self.quota.state.lock().map_err(|_| full())?;
        let initial = state.entries.len();
        let paths = self.quota.expired_paths(&state)?;
        let result = paths
            .into_iter()
            .filter(|path| path != &snapshots && path.starts_with(&snapshots))
            .try_for_each(|path| {
                check_deadline(self.quota.deadline)?;
                self.quota.remove_entry(&mut state, &path)?;
                for parent in path.ancestors().skip(1) {
                    if parent == snapshots
                        || !parent.starts_with(&snapshots)
                        || fs::remove_dir(parent).is_err()
                    {
                        break;
                    }
                }
                Ok(())
            });
        if state.entries.len() != initial {
            self.quota.save(&state)?;
        }
        result
    }
}

fn control(path: &str) -> bool {
    matches!(
        path,
        ".cache-ledger.json"
            | ".cache-ledger.next"
            | "archive/index.sqlite3"
            | "archive/index.sqlite3-journal"
    ) || !path.contains('/') && is_lock_filename(path)
}

impl CacheQuota {
    fn ledger_limit(control_bytes: u64) -> usize {
        (control_bytes / 4).min(2 * 1024 * 1024) as usize
    }

    fn open(
        root: &Path,
        now: DateTime<Utc>,
        deadline: Instant,
        max_bytes: u64,
        control_bytes: u64,
    ) -> Result<Self, ReportError> {
        let root = normalized_path(&std::path::absolute(root)?);
        let canonical_root = normalized_path(&fs::canonicalize(&root)?);
        let ledger = root.join(".cache-ledger.json");
        let entries: BTreeMap<String, Entry> = if ledger.exists() {
            if fs::metadata(&ledger)?.len() > Self::ledger_limit(control_bytes) as u64 {
                return Err(full());
            }
            serde_json::from_slice(&fs::read(&ledger)?)?
        } else {
            BTreeMap::new()
        };
        let quota = Self {
            root,
            canonical_root,
            now,
            deadline,
            max_bytes,
            control_bytes,
            state: Mutex::new(State {
                used: 0,
                reserved: 0,
                reserved_ledger: 0,
                entries,
            }),
        };
        {
            let mut state = quota.state.lock().map_err(|_| full())?;
            let mut uninstalled = Vec::new();
            for (key, _) in state.entries.iter().filter(|(_, entry)| entry.pending) {
                check_deadline(deadline)?;
                if !quota.path(key)?.try_exists()? {
                    uninstalled.push(key.clone());
                }
            }
            for key in uninstalled {
                state.entries.remove(&key);
            }
            let (used, control_used) = quota.measure(&state.entries)?;
            if control_used > control_bytes {
                return Err(full());
            }
            state.used = used;
            quota.save(&state)?;
            for entry in state.entries.values_mut() {
                entry.pending = false;
            }
        }
        Ok(quota)
    }

    pub fn path(&self, relative: &str) -> Result<PathBuf, ReportError> {
        let p = Path::new(relative);
        if relative.is_empty() || p.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(ReportError::new(
                "PROCESSING_PATH_INVALID",
                "处理材料必须位于固定处理区",
            ));
        }
        let path = self.root.join(p);
        reject_redirects(&path, "PROCESSING_PATH_REDIRECTED")?;
        Ok(path)
    }

    fn relative(&self, path: &Path) -> Result<String, ReportError> {
        let path = normalized_path(&std::path::absolute(path)?);
        // Snapshots use the canonical root even when the configured root is a Windows short path.
        let relative = path
            .strip_prefix(&self.root)
            .or_else(|_| path.strip_prefix(&self.canonical_root))
            .map_err(|_| ReportError::new("PROCESSING_PATH_INVALID", "写入超出处理区"))?;
        let relative = relative.to_string_lossy().replace('\\', "/");
        if self.path(&relative)? != path {
            reject_redirects(&path, "PROCESSING_PATH_REDIRECTED")?;
        }
        if control(&relative) {
            return Err(ReportError::new(
                "PROCESSING_PATH_INVALID",
                "材料不能覆盖控制文件",
            ));
        }
        Ok(relative)
    }

    fn measure(&self, entries: &BTreeMap<String, Entry>) -> Result<(u64, u64), ReportError> {
        let mut used = 0u64;
        let mut controls = 0u64;
        let read_failed = || ReportError::new("PROCESSING_READ_FAILED", "无法核对处理区");
        for entry in self.measured_files(&self.root, read_failed) {
            let (entry, size) = entry?;
            let relative = entry
                .path()
                .strip_prefix(&self.root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if control(&relative) {
                controls = controls.saturating_add(size);
            } else if entries.contains_key(relative.as_str())
                || !Path::new(&relative).starts_with(SNAPSHOTS_SUBDIR)
                    && relative
                        .match_indices('/')
                        .any(|(index, _)| entries.contains_key(&relative[..index]))
            {
                used = used.saturating_add(size);
            } else {
                return Err(ReportError::new(
                    "PROCESSING_UNKNOWN_FILE",
                    format!("处理区存在未登记文件：{relative}"),
                ));
            }
        }
        Ok((used, controls))
    }

    fn save(&self, state: &State) -> Result<(), ReportError> {
        let bytes = serde_json::to_vec(&state.entries)?;
        if bytes.len() + state.reserved_ledger > Self::ledger_limit(self.control_bytes) {
            return Err(full());
        }
        let next = self.root.join(".cache-ledger.next");
        reject_redirects(&next, "PROCESSING_PATH_REDIRECTED")?;
        let mut file = fs::File::create(&next)?;
        write_synced(&mut file, &bytes)?;
        drop(file);
        fs::rename(next, self.root.join(".cache-ledger.json"))?;
        Ok(())
    }

    pub fn reserve(self: &Arc<Self>, bytes: u64) -> Result<CacheReservation, ReportError> {
        check_deadline(self.deadline)?;
        let mut state = self.state.lock().map_err(|_| full())?;
        if self
            .remaining(&state)
            .is_none_or(|remaining| bytes > remaining)
        {
            return Err(full());
        }
        state.reserved += bytes;
        Ok(CacheReservation {
            quota: Arc::clone(self),
            bytes,
            ledger_bytes: 0,
            paths: BTreeMap::new(),
        })
    }

    pub(crate) fn check_snapshot(&self, path: &Path, exists: bool) -> Result<(), ReportError> {
        let key = self.relative(path)?;
        let state = self.state.lock().map_err(|_| full())?;
        match (state.entries.get(&key), exists) {
            (None, false) | (Some(Entry { pending: false, .. }), true) => Ok(()),
            (None, true) => Err(ReportError::new("PROCESSING_UNKNOWN_FILE", "快照未登记")),
            _ => Err(ReportError::new(
                "PROCESSING_WRITE_CONFLICT",
                "快照登记状态已变化",
            )),
        }
    }

    pub fn used_bytes(&self) -> Result<u64, ReportError> {
        Ok(self.state.lock().map_err(|_| full())?.used + self.control_bytes)
    }

    pub fn write(self: &Arc<Self>, path: &Path, bytes: &[u8]) -> Result<(), ReportError> {
        write_immutable(
            path,
            bytes,
            Some(&mut self.reserve(write_reservation_bytes(bytes.len() as u64))?),
            "PROCESSING_PATH_REDIRECTED",
            |error| Err(error.into()),
        )
    }

    pub fn expired(&self) -> Result<Vec<PathBuf>, ReportError> {
        let state = self.state.lock().map_err(|_| full())?;
        self.expired_paths(&state)
    }

    fn expired_paths(&self, state: &State) -> Result<Vec<PathBuf>, ReportError> {
        let Some(cutoff) = self
            .now
            .checked_sub_signed(chrono::Duration::days(RETENTION_DAYS))
        else {
            return Ok(Vec::new());
        };
        state
            .entries
            .iter()
            .filter(|(_, entry)| !entry.pending && entry.created < cutoff)
            .map(|(path, _)| self.path(path))
            .collect()
    }

    pub fn available_bytes(&self) -> Result<u64, ReportError> {
        let state = self.state.lock().map_err(|_| full())?;

        Ok(self.remaining(&state).unwrap_or(0))
    }

    fn remaining(&self, state: &State) -> Option<u64> {
        self.max_bytes
            .checked_sub(self.control_bytes)?
            .checked_sub(state.used)?
            .checked_sub(state.reserved)
    }

    /// The caller must release database references before removing a registered object.
    pub fn remove(&self, path: &Path) -> Result<(), ReportError> {
        let mut state = self.state.lock().map_err(|_| full())?;
        self.remove_entry(&mut state, path)?;
        self.save(&state)
    }

    fn remove_entry(&self, state: &mut State, path: &Path) -> Result<(), ReportError> {
        let relative = self.relative(path)?;
        let entry = state
            .entries
            .get(&relative)
            .ok_or_else(|| ReportError::new("PROCESSING_UNKNOWN_FILE", "禁止清理未登记材料"))?;
        if entry.pending {
            return Err(ReportError::new(
                "PROCESSING_WRITE_CONFLICT",
                "禁止清理待写材料",
            ));
        }
        if let Some((_, expected)) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(parse_snapshot_filename)
        {
            if optional_file_sha256(path, "PROCESSING_PATH_REDIRECTED")?
                .is_some_and(|actual| actual != expected)
            {
                return Err(ReportError::new(
                    "SNAPSHOT_HASH_MISMATCH",
                    "已登记的快照内容发生变化，保留原文件",
                ));
            }
        }
        let size = self.remove_path(path)?;
        state.used = state.used.saturating_sub(size);
        state.entries.remove(&relative);
        Ok(())
    }

    fn measured_files(
        &self,
        root: &Path,
        read_failed: fn() -> ReportError,
    ) -> impl Iterator<Item = Result<(walkdir::DirEntry, u64), ReportError>> + '_ {
        walkdir::WalkDir::new(root)
            .follow_links(false)
            .max_open(16)
            .into_iter()
            .filter_map(move |entry| {
                let read = || -> Result<_, ReportError> {
                    check_deadline(self.deadline)?;
                    let entry = entry.map_err(|_| read_failed())?;
                    reject_redirects(entry.path(), "PROCESSING_PATH_REDIRECTED")?;
                    if !entry.file_type().is_file() {
                        return Ok(None);
                    }
                    let size = entry.metadata().map_err(|_| full())?.len();
                    Ok(Some((entry, size)))
                };
                read().transpose()
            })
    }

    fn material_info(&self, path: &Path) -> Result<Option<fs::Metadata>, ReportError> {
        check_deadline(self.deadline)?;
        reject_redirects(path, "PROCESSING_PATH_REDIRECTED")?;
        match fs::symlink_metadata(path) {
            Ok(info) => Ok(Some(info)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn size(&self, path: &Path) -> Result<u64, ReportError> {
        match self.material_info(path)? {
            Some(info) if info.is_file() => Ok(info.len()),
            Some(_) => self
                .measured_files(path, full)
                .try_fold(0_u64, |sum, item| Ok(sum.saturating_add(item?.1))),
            None => Ok(0),
        }
    }

    fn remove_path(&self, path: &Path) -> Result<u64, ReportError> {
        let Some(info) = self.material_info(path)? else {
            return Ok(0);
        };
        if !info.is_file() {
            return Err(ReportError::new(
                "PROCESSING_WRITE_CONFLICT",
                "登记路径不是普通文件",
            ));
        }
        fs::remove_file(path)?;
        Ok(info.len())
    }
}

pub struct CacheReservation {
    quota: Arc<CacheQuota>,
    bytes: u64,
    ledger_bytes: usize,
    paths: BTreeMap<PathBuf, (String, TrackedPath)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrackedPath {
    Owned,
    Uninstalled,
    VerifiedExisting,
}

impl CacheReservation {
    pub(crate) fn reserve_ledger(
        &mut self,
        inputs: &[PathBuf],
        output: &Path,
    ) -> Result<(), ReportError> {
        let entry = |pending| Entry {
            created: self.quota.now,
            pending,
        };
        let mut additions = BTreeMap::new();
        for input in inputs {
            additions.insert(self.quota.relative(input)?, entry(false));
        }
        let output_key = self.quota.relative(output)?;
        let (directory, _) = output_key.rsplit_once('/').ok_or_else(full)?;
        let temporary = format!(
            "{directory}/{STAGE_PREFIX}{}",
            "0".repeat(STAGE_RANDOM_CHARS)
        );
        additions.insert(temporary, entry(true));
        additions.insert(output_key, entry(true));
        let mut state = self.quota.state.lock().map_err(|_| full())?;
        let growth =
            serde_json::to_vec(&additions)?.len() - 1 - usize::from(state.entries.is_empty());
        let reserved = state.reserved_ledger - self.ledger_bytes + growth;
        if serde_json::to_vec(&state.entries)?.len() + reserved
            > CacheQuota::ledger_limit(self.quota.control_bytes)
        {
            return Err(full());
        }
        state.reserved_ledger = reserved;
        self.ledger_bytes = growth;
        Ok(())
    }

    pub fn track(&mut self, path: &Path) -> Result<(), ReportError> {
        self.track_paths(&[(path, TrackedPath::Owned)])
    }

    fn track_immutable(&mut self, path: &Path, temporary: &Path) -> Result<(), ReportError> {
        self.track_paths(&[
            (path, TrackedPath::Uninstalled),
            (temporary, TrackedPath::Uninstalled),
        ])
    }

    fn stage_immutable(
        &mut self,
        path: &Path,
        parent: &Path,
    ) -> Result<tempfile::NamedTempFile, ReportError> {
        let mut registration_error = None;
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let temporary = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .rand_bytes(STAGE_RANDOM_CHARS)
            .make_in(parent, |candidate| {
                self.track_immutable(path, candidate).map_err(|error| {
                    registration_error = Some(error);
                    std::io::Error::other("stage registration failed")
                })?;
                options.open(candidate).map_err(std::io::Error::other)
            })
            .map_err(|error| registration_error.unwrap_or_else(|| error.into()))?;
        self.paths.get_mut(temporary.path()).unwrap().1 = TrackedPath::Owned;
        Ok(temporary)
    }

    fn track_paths(&mut self, paths: &[(&Path, TrackedPath)]) -> Result<(), ReportError> {
        let mut state = self.quota.state.lock().map_err(|_| full())?;
        let mut tracked: BTreeMap<_, (String, TrackedPath)> = BTreeMap::new();
        for &(path, kind) in paths {
            let key = self.quota.relative(path)?;
            if state.entries.contains_key(&key)
                || tracked.values().any(|(tracked_key, _)| tracked_key == &key)
                || path.try_exists()?
            {
                return Err(ReportError::new(
                    "PROCESSING_WRITE_CONFLICT",
                    "处理路径已经存在",
                ));
            }
            tracked.insert(path.to_owned(), (key, kind));
        }
        let entries = tracked.values().map(|(key, _)| {
            (
                key.clone(),
                Entry {
                    created: self.quota.now,
                    pending: true,
                },
            )
        });
        state.entries.extend(entries);
        state.reserved_ledger -= std::mem::take(&mut self.ledger_bytes);
        if let Err(error) = self.quota.save(&state) {
            for (key, _) in tracked.values() {
                state.entries.remove(key);
            }
            return Err(error);
        }
        self.paths.append(&mut tracked);
        Ok(())
    }

    fn commit_immutable(
        &mut self,
        path: &Path,
        installed: ImmutableInstall,
    ) -> Result<(), ReportError> {
        self.paths.get_mut(path).unwrap().1 = match installed {
            ImmutableInstall::Created => TrackedPath::Owned,
            ImmutableInstall::VerifiedExisting => TrackedPath::VerifiedExisting,
        };
        self.commit_paths(&[path.to_owned()])
    }

    pub fn commit(mut self, paths: &[PathBuf]) -> Result<(), ReportError> {
        self.commit_paths(paths)
    }

    fn commit_paths(&mut self, paths: &[PathBuf]) -> Result<(), ReportError> {
        let mut total = 0u64;
        let mut retained = 0u64;
        for path in self.paths.keys() {
            let size = self.quota.size(path)?;
            total = total.saturating_add(size);
            if paths.contains(path) {
                retained = retained.saturating_add(size);
            }
        }
        if total > self.bytes || paths.iter().any(|path| !self.paths.contains_key(path)) {
            return Err(full());
        }
        let mut state = self.quota.state.lock().map_err(|_| full())?;
        for (path, (key, _)) in &self.paths {
            if paths.contains(path) {
                state.entries.get_mut(key).ok_or_else(full)?.pending = false;
            } else {
                self.quota.remove_path(path)?;
                state.entries.remove(key);
            }
        }
        self.quota.save(&state)?;
        state.used = state.used.saturating_add(retained);
        state.reserved -= retained;
        self.bytes -= retained;
        self.paths.clear();
        Ok(())
    }

    pub(crate) fn shrink_to(&mut self, bytes: u64) -> Result<(), ReportError> {
        let release = self.bytes.checked_sub(bytes).ok_or_else(full)?;
        self.quota.state.lock().map_err(|_| full())?.reserved -= release;
        self.bytes = bytes;
        Ok(())
    }
}

impl Drop for CacheReservation {
    fn drop(&mut self) {
        if let Ok(mut state) = self.quota.state.lock() {
            state.reserved -= self.bytes;
            state.reserved_ledger -= self.ledger_bytes;
            if self.paths.is_empty() {
                return;
            }
            let mut residual = 0_u64;
            for (path, (key, kind)) in &self.paths {
                let forget = match kind {
                    TrackedPath::Uninstalled => true,
                    TrackedPath::VerifiedExisting => false,
                    TrackedPath::Owned => self.quota.remove_path(path).is_ok(),
                };
                if forget {
                    state.entries.remove(key);
                } else {
                    // Keep verified files and failed cleanups pending and charged.
                    if let Some(entry) = state.entries.get_mut(key) {
                        entry.pending = true;
                    }
                    residual = residual.saturating_add(self.quota.size(path).unwrap_or(self.bytes));
                }
            }
            state.used = state.used.saturating_add(residual);
            let _ = self.quota.save(&state);
        }
    }
}

pub(crate) const fn write_reservation_bytes(bytes: u64) -> u64 {
    // The staged and installed names may coexist until the temporary handle closes.
    bytes.saturating_mul(2)
}

pub(crate) fn write_immutable(
    path: &Path,
    bytes: &[u8],
    mut reservation: Option<&mut CacheReservation>,
    redirect_code: &'static str,
    verify_existing: impl FnOnce(std::io::Error) -> Result<(), ReportError>,
) -> Result<(), ReportError> {
    if let Some(held) = &reservation {
        check_deadline(held.quota.deadline)?;
        held.quota.relative(path)?;
        if held.bytes < write_reservation_bytes(bytes.len() as u64) {
            return Err(full());
        }
    }
    let installed = write_immutable_file(
        path,
        bytes,
        redirect_code,
        |parent| match &mut reservation {
            Some(reservation) => reservation.stage_immutable(path, parent),
            None => temporary_file(parent),
        },
        verify_existing,
    )?;
    if let Some(reservation) = reservation {
        reservation.commit_immutable(path, installed)?;
    }
    Ok(())
}

pub fn check_deadline(deadline: Instant) -> Result<(), ReportError> {
    if Instant::now() >= deadline {
        Err(ReportError::new("PROCESSING_DEADLINE", "处理预算已耗尽"))
    } else {
        Ok(())
    }
}

pub(crate) fn measure_directory_bounded(root: &Path, deadline: Instant) -> (u64, bool) {
    let mut bytes = 0u64;
    let mut complete = true;
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        if Instant::now() >= deadline {
            complete = false;
            break;
        }
        match entry {
            Ok(entry) if entry.file_type().is_file() => match entry.metadata() {
                Ok(metadata) => bytes = bytes.saturating_add(metadata.len()),
                Err(_) => complete = false,
            },
            Ok(entry) if entry.path_is_symlink() => complete = false,
            Err(_) => complete = false,
            _ => {}
        }
    }
    (bytes, complete)
}

fn full() -> ReportError {
    ReportError::new("PROCESSING_CACHE_FULL", "处理缓存容量不足，当前材料已暂缓")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTENT: &[u8] = b"model snapshot\0\xff";

    #[test]
    fn session_uses_historical_snapshot_root_and_personal_lock() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("daily_cache");
        let session = ProcessingSession::acquire(
            dir.path(),
            Utc::now(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            session.snapshots_dir(),
            normalized_path(&root.join("snapshots"))
        );
        assert_eq!(snapshots_dir(dir.path()), root.join("snapshots"));
        assert!(ReportLock::is_held(&root.join("processing"), "personal"));
        let target = normalized_path(&root.canonicalize().unwrap().join("processing"));
        let identity = target.to_string_lossy();
        #[cfg(windows)]
        let identity = identity.replace('/', "\\").to_lowercase();
        let hash = crate::infra::json::digest(format!("{identity}\0personal").as_bytes());
        assert!(root.join(format!(".report-{}.lock", &hash[..24])).is_file());
        assert_eq!(
            acquire_lock(&root, Duration::ZERO).err().unwrap().code,
            "REPORT_ALREADY_RUNNING"
        );
        drop(session);
        assert!(acquire_lock(&root, Duration::ZERO).is_ok());
    }

    fn open(root: &Path) -> Arc<CacheQuota> {
        Arc::new(
            CacheQuota::open(
                root,
                Utc::now(),
                Instant::now() + Duration::from_secs(30),
                32_768,
                8_192,
            )
            .unwrap(),
        )
    }

    fn install_snapshot(
        quota: &Arc<CacheQuota>,
        path: &Path,
        after_tracking: impl FnOnce(&Path) -> Result<(), ReportError>,
        verify_existing: impl FnOnce(std::io::Error) -> Result<(), ReportError>,
    ) -> Result<(), ReportError> {
        let mut reservation = quota.reserve(write_reservation_bytes(CONTENT.len() as u64))?;
        let installed = write_immutable_file(
            path,
            CONTENT,
            "SNAPSHOT_PATH_REDIRECTED",
            |parent| {
                let temporary = reservation.stage_immutable(path, parent)?;
                after_tracking(temporary.path())?;
                Ok(temporary)
            },
            verify_existing,
        )?;
        reservation.commit_immutable(path, installed)
    }

    #[test]
    fn stage_registration_precedes_creation_and_never_claims_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snapshot.json");
        let temporary = dir.path().join(".tmp123456");
        let quota = open(dir.path());
        let mut reservation = quota.reserve(128).unwrap();
        reservation.track_immutable(&path, &temporary).unwrap();
        assert!(!temporary.exists() && !path.exists());
        let ledger: BTreeMap<String, Entry> =
            serde_json::from_slice(&fs::read(dir.path().join(".cache-ledger.json")).unwrap())
                .unwrap();
        assert!(ledger[".tmp123456"].pending && ledger["snapshot.json"].pending);
        fs::write(&temporary, b"external").unwrap();
        drop(reservation);
        assert_eq!(fs::read(&temporary).unwrap(), b"external");
        let mut next = quota.reserve(128).unwrap();
        assert_eq!(
            next.track_immutable(&path, &temporary).unwrap_err().code,
            "PROCESSING_WRITE_CONFLICT"
        );
        drop(next);
        assert_eq!(fs::read(&temporary).unwrap(), b"external");
        assert_eq!(
            quota.remove(&temporary).unwrap_err().code,
            "PROCESSING_UNKNOWN_FILE"
        );
    }

    #[test]
    fn restart_can_account_for_both_links_at_the_exact_pending_ledger_limit() {
        let dir = tempfile::tempdir().unwrap();
        let acquire = || {
            ProcessingSession::at(
                dir.path(),
                DateTime::from_timestamp(1_798_000_000, 0).unwrap(),
                Instant::now() + Duration::from_secs(30),
                32_768,
                4 * 286,
                Duration::ZERO,
            )
            .unwrap()
        };
        let session = acquire();
        let folder = session.snapshots_dir().join("a".repeat(32));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(format!("model-request-{}.json", "b".repeat(64)));
        let temporary = folder.join(".tmp123456");
        let mut reservation = session.quota.reserve(128).unwrap();
        reservation.track_immutable(&path, &temporary).unwrap();
        fs::write(&temporary, CONTENT).unwrap();
        fs::hard_link(&temporary, &path).unwrap();
        std::mem::forget(reservation);
        drop(session);

        let recovered = acquire();
        assert_eq!(
            recovered.quota.used_bytes().unwrap(),
            4 * 286 + 2 * CONTENT.len() as u64
        );
        for file in [&path, &temporary] {
            recovered.quota.check_snapshot(file, true).unwrap();
            assert_eq!(fs::read(file).unwrap(), CONTENT);
        }
        recovered.quota.remove(&temporary).unwrap();
        assert_eq!(fs::read(path).unwrap(), CONTENT);
    }

    #[test]
    fn failed_staging_leaves_an_external_destination_unregistered() {
        let dir = tempfile::tempdir().unwrap();
        let quota = open(dir.path());
        let path = quota.root.join("snapshot.json");
        let mut temporary_path = PathBuf::new();
        let error = install_snapshot(
            &quota,
            &path,
            |temporary| {
                temporary_path = temporary.to_owned();
                fs::write(&path, b"external")?;
                Err(full())
            },
            |_| panic!("staging failed before installation"),
        )
        .unwrap_err();
        assert_eq!(error.code, "PROCESSING_CACHE_FULL");
        assert!(!temporary_path.exists());
        assert_eq!(
            quota.remove(&path).unwrap_err().code,
            "PROCESSING_UNKNOWN_FILE"
        );
        assert_eq!(fs::read(&path).unwrap(), b"external");
        assert_eq!(quota.available_bytes().unwrap(), 24_576);
    }

    #[test]
    fn failed_ledger_commit_rolls_back_an_owned_installation() {
        let dir = tempfile::tempdir().unwrap();
        let quota = open(dir.path());
        let path = quota.root.join("snapshot.json");
        let error = install_snapshot(
            &quota,
            &path,
            |_| Ok(fs::create_dir(quota.root.join(".cache-ledger.next"))?),
            |_| panic!("destination was vacant"),
        )
        .unwrap_err();
        assert_eq!(error.code, "IO_FAILED");
        assert!(!path.exists());
        assert_eq!(quota.available_bytes().unwrap(), 24_576);
    }

    #[test]
    fn verified_external_snapshot_survives_ledger_failure_and_remains_charged() {
        for fail_save in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let quota = open(dir.path());
            let path = quota.root.join("snapshot.json");
            let mut temporary_path = PathBuf::new();
            let blocker = quota.root.join(".cache-ledger.next");
            let result = install_snapshot(
                &quota,
                &path,
                |temporary| {
                    temporary_path = temporary.to_owned();
                    Ok(fs::write(&path, CONTENT)?)
                },
                |_| {
                    assert_eq!(fs::read(&path)?, CONTENT);
                    if fail_save {
                        fs::create_dir(&blocker)?;
                    }
                    Ok(())
                },
            );
            if fail_save {
                assert_eq!(result.unwrap_err().code, "IO_FAILED");
                fs::remove_dir(&blocker).unwrap();
            } else {
                result.unwrap();
            }
            assert!(!temporary_path.exists());
            assert_eq!(fs::read(&path).unwrap(), CONTENT);
            assert_eq!(
                quota.available_bytes().unwrap(),
                24_576 - CONTENT.len() as u64
            );
            drop(quota);
            assert_eq!(
                open(dir.path()).used_bytes().unwrap(),
                8_192 + CONTENT.len() as u64
            );
        }
    }
}
