//! One OS lock and one shared reservation pool for every personal processing writer.
use crate::{
    infra::{
        fs::{
            checked_metadata, immutable_file_info as file_info, normalized_path, reject_redirects,
            write_immutable_file, write_synced, FileId, ImmutableInstall,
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
    sync::{Arc, Mutex, MutexGuard},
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
const LEDGER: &str = ".cache-ledger.json";
const NEXT: &str = ".cache-ledger.next";
const RECOVERY_STAGE: &str = ".cache-ledger.next-";

fn conflict() -> ReportError {
    ReportError::new(
        "PROCESSING_WRITE_CONFLICT",
        "处理文件归属不明或已发生变化，保留原文件",
    )
}

fn check_file(file: &fs::File, owner: &fs::File) -> Result<FileId, ReportError> {
    let id = file_info(file)?.0;
    if id != file_info(owner)?.0 {
        return Err(conflict());
    }
    Ok(id)
}

fn check_single_link(path: &Path, id: FileId) -> Result<(), ReportError> {
    if file_info(&fs::File::open(path)?)? != (id, 1) {
        return Err(conflict());
    }
    Ok(())
}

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
    #[serde(skip)]
    charged: u64,
    #[serde(skip)]
    verified: Option<FileId>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct LedgerHold {
    unwritten: usize,
    reduction: usize,
}

#[derive(Default)]
struct State {
    used: u64,
    other_controls: u64,
    reserved: u64,
    holds: Vec<LedgerHold>,
    entries: BTreeMap<String, Entry>,
    encoded_len: Option<usize>,
    ledger: Option<fs::File>,
    deferred: bool,
}

impl State {
    fn replace_hold(&mut self, old: LedgerHold, new: LedgerHold) {
        if old.reduction != 0 {
            let index = self.holds.iter().position(|h| *h == old).unwrap();
            self.holds.swap_remove(index);
        }
        if new.reduction != 0 {
            self.holds.push(new);
        }
    }

    fn with_hold(
        &mut self,
        current: &mut LedgerHold,
        next: LedgerHold,
        apply: impl FnOnce(&mut Self) -> Result<(), ReportError>,
    ) -> Result<(), ReportError> {
        self.replace_hold(*current, next);
        if let Err(error) = apply(self) {
            self.replace_hold(next, *current);
            return Err(error);
        }
        *current = next;
        Ok(())
    }

    fn ledger_len(&mut self) -> Result<usize, ReportError> {
        match self.encoded_len {
            Some(len) => Ok(len),
            None => Ok(self.encode()?.len()),
        }
    }

    // Reservations need the exact JSON length, including escaped keys and timestamps.
    fn encode(&mut self) -> Result<Vec<u8>, ReportError> {
        let bytes = serde_json::to_vec(&self.entries)?;
        self.encoded_len = Some(bytes.len());
        Ok(bytes)
    }

    fn entries_mut(&mut self) -> &mut BTreeMap<String, Entry> {
        self.encoded_len = None;
        &mut self.entries
    }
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
            // Lock acquisition consumes the caller's original application budget.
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
        let mut state = self.quota.lock()?;
        if state.deferred {
            return Ok(());
        }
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
            self.quota.save(&mut state)?;
        }
        result
    }
}

fn control_file(path: &Path) -> Result<fs::File, ReportError> {
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        };
        options
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    Ok(options.open(path)?)
}

// 台账与快照使用相同的随机后缀，前缀、目录和大小写规则由各自的所有权判断保留。
fn valid_stage_suffix(suffix: &str) -> bool {
    suffix.len() == STAGE_RANDOM_CHARS && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn control(path: &str) -> bool {
    #[cfg(windows)]
    let lower = path.to_ascii_lowercase();
    #[cfg(windows)]
    let path = lower.as_str();
    matches!(
        path,
        LEDGER | NEXT | "archive/index.sqlite3" | "archive/index.sqlite3-journal"
    ) || !path.contains('/')
        && (is_lock_filename(path)
            || path
                .strip_prefix(RECOVERY_STAGE)
                .is_some_and(valid_stage_suffix))
}

fn cache_key(mut key: String) -> String {
    if cfg!(windows) {
        let end = key.find('/').unwrap_or(key.len());
        let root = &mut key[..end];
        if root.eq_ignore_ascii_case(SNAPSHOTS_SUBDIR) {
            root.make_ascii_lowercase();
        }
    }
    key
}

impl CacheQuota {
    fn entry(&self, pending: bool) -> Entry {
        Entry {
            created: self.now,
            pending,
            charged: 0,
            verified: None,
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>, ReportError> {
        self.state.lock().map_err(|_| full())
    }

    fn check_ledger(&self, bytes: u64) -> Result<(), ReportError> {
        if bytes > (self.control_bytes / 4).min(2 * 1024 * 1024) {
            return Err(full());
        }
        Ok(())
    }

    fn control_space(&self, state: &State) -> Result<(bool, u64, u64), ReportError> {
        let next = self.root.join(NEXT);
        let mut fixed = state.other_controls;
        let occupied = self.material_info(&next)?;
        if let Some(info) = &occupied {
            if !info.is_file() {
                return Err(ReportError::new(
                    ReportError::IO_FAILED,
                    "临时台账路径不可用",
                ));
            }
            let file = control_file(&next)?;
            let metadata = file.metadata()?;
            if crate::infra::fs::is_redirect(&metadata) || file_info(&file)?.1 != 1 {
                return Err(conflict());
            }
            fixed = fixed.saturating_add(metadata.len());
        }
        let old = match &state.ledger {
            Some(file) => file.metadata()?.len(),
            None => 0,
        };
        let free = self
            .control_bytes
            .checked_sub(fixed)
            .and_then(|v| v.checked_sub(old))
            .ok_or_else(full)?;
        Ok((occupied.is_some(), old, free))
    }

    fn check_control(&self, state: &State, encoded: usize) -> Result<bool, ReportError> {
        let reserved: usize = state.holds.iter().map(|h| h.unwritten).sum();
        let proposed =
            (encoded + reserved - usize::from(reserved != 0 && state.entries.is_empty())) as u64;
        self.check_ledger(proposed)?;
        let (occupied, old, free) = self.control_space(state)?;
        let committed = state
            .holds
            .iter()
            .map(|h| proposed.saturating_sub(h.reduction as u64))
            .max()
            .unwrap_or(0);
        if proposed.saturating_add(committed.saturating_sub(old)) > free {
            return Err(full());
        }
        Ok(occupied)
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
        let ledger = root.join(LEDGER);
        let quota = Self {
            root,
            canonical_root,
            now,
            deadline,
            max_bytes,
            control_bytes,
            state: Mutex::default(),
        };
        {
            let mut state = quota.lock()?;
            reject_redirects(&ledger, "PROCESSING_PATH_REDIRECTED")?;
            let mut pending = Vec::new();
            let mut original = Vec::new();
            if ledger.try_exists()? {
                let file = fs::File::open(&ledger)?;
                let size = file.metadata()?.len();
                quota.check_ledger(size)?;
                if file_info(&file)?.1 != 1 {
                    return Err(conflict());
                }
                original.resize(size as usize, 0);
                std::io::Read::read_exact(&mut &file, &mut original)?;
                let entries: BTreeMap<String, Entry> = serde_json::from_slice(&original)?;
                state.ledger = Some(file);
                for (key, entry) in entries {
                    let key = cache_key(key);
                    if entry.pending {
                        pending.push((key.clone(), entry.created));
                    }
                    if state.entries.insert(key, entry).is_some() {
                        return Err(ReportError::new(
                            "PROCESSING_WRITE_CONFLICT",
                            "处理台账路径重复",
                        ));
                    }
                }
            }
            let recovered = quota.recover(&mut state, pending)?;
            (state.used, state.other_controls) =
                quota.measure(&quota.root, Some(&mut state.entries))?;
            // Persist before changing true to false: a full recovered ledger may have no spare byte.
            let bytes = state.encode()?;
            if let Some(owner) = &state.ledger {
                check_single_link(&ledger, file_info(owner)?.0)?;
                let (_, _, free) = quota.control_space(&state)?;
                state.deferred = bytes != original && bytes.len() as u64 > free;
            }
            if bytes != original && !state.deferred {
                quota.save_encoded(&mut state, &bytes)?;
            }
            for (key, id) in recovered {
                let entry = state.entries_mut().get_mut(&key).unwrap();
                entry.pending = false;
                entry.verified = Some(id);
            }
        }
        Ok(quota)
    }

    fn recover(
        &self,
        state: &mut State,
        pending: Vec<(String, DateTime<Utc>)>,
    ) -> Result<Vec<(String, FileId)>, ReportError> {
        let mut targets = BTreeMap::new();
        let mut stages = Vec::new();
        let mut recovered = Vec::new();
        for (key, created) in pending {
            check_deadline(self.deadline)?;
            let path = self.path(&key)?;
            let Some(info) = self.material_info(&path)? else {
                state.entries_mut().remove(&key);
                continue;
            };
            if !info.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let hash = parse_snapshot_filename(name).map(|(_, hash)| hash);
            if hash.is_none()
                && !name
                    .strip_prefix(STAGE_PREFIX)
                    .is_some_and(valid_stage_suffix)
            {
                continue;
            }
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            let Ok((id, links)) = file_info(&file) else {
                continue;
            };
            let pair = (path.parent().unwrap().to_owned(), created, id);
            if let Some(hash) = hash {
                if links > 2
                    || info.len() > self.max_bytes
                    || !daily_parsers::reader_sha256(file).is_ok_and(|actual| actual == hash)
                {
                    continue;
                }
                if links == 2 {
                    targets.insert(pair, key);
                } else if links == 1 {
                    state.entries.get_mut(&key).unwrap().verified = Some(id);
                }
            } else if links == 2 {
                stages.push((pair, key));
            }
        }
        for (pair, stage) in stages {
            if let Some(target) = targets.remove(&pair) {
                recovered.extend([(stage, pair.2), (target, pair.2)]);
            }
        }
        Ok(recovered)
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
        Ok(cache_key(relative))
    }

    // At startup classify every file against the ledger. For a tracked directory,
    // charge all descendants to that reservation, including control-like names.
    fn measure(
        &self,
        root: &Path,
        mut ledger: Option<&mut BTreeMap<String, Entry>>,
    ) -> Result<(u64, u64), ReportError> {
        let mut used = 0u64;
        let mut controls = 0u64;
        for entry in walkdir::WalkDir::new(root).follow_links(false).max_open(16) {
            check_deadline(self.deadline)?;
            let entry = entry.map_err(|_| match ledger {
                Some(_) => ReportError::new(ReportError::PROCESSING_READ_FAILED, "无法核对处理区"),
                None => full(),
            })?;
            reject_redirects(entry.path(), "PROCESSING_PATH_REDIRECTED")?;
            if !entry.file_type().is_file() {
                continue;
            }
            let size = entry.metadata().map_err(|_| full())?.len();
            let Some(entries) = ledger.as_deref_mut() else {
                used = used.saturating_add(size);
                continue;
            };
            let relative = entry.path().strip_prefix(root).unwrap();
            let relative = cache_key(relative.to_string_lossy().replace('\\', "/"));
            let mut owner = relative.as_str();
            while !entries.contains_key(owner)
                && !Path::new(&relative).starts_with(SNAPSHOTS_SUBDIR)
            {
                let Some((parent, _)) = owner.rsplit_once('/') else {
                    break;
                };
                owner = parent;
            }
            if let Some(entry) = entries.get_mut(owner) {
                entry.charged = entry.charged.saturating_add(size);
                used = used.saturating_add(size);
                continue;
            }
            if !control(&relative) {
                return Err(ReportError::new(
                    "PROCESSING_UNKNOWN_FILE",
                    format!("处理区存在未登记文件：{relative}"),
                ));
            }
            if !relative.eq_ignore_ascii_case(LEDGER) && !relative.eq_ignore_ascii_case(NEXT) {
                let bytes = if is_lock_filename(&relative) {
                    control_file(entry.path())?.metadata()?.len()
                } else {
                    size
                };
                controls = controls.saturating_add(bytes);
            }
        }
        Ok((used, controls))
    }

    fn save(&self, state: &mut State) -> Result<(), ReportError> {
        let bytes = state.encode()?;
        self.save_encoded(state, &bytes)
    }

    fn save_encoded(&self, state: &mut State, bytes: &[u8]) -> Result<(), ReportError> {
        let mut stage = tempfile::Builder::new();
        if self.check_control(state, bytes.len())? {
            stage.prefix(RECOVERY_STAGE).rand_bytes(STAGE_RANDOM_CHARS);
        } else {
            stage.prefix(NEXT).rand_bytes(0);
        }
        let mut stage = stage.make_in(&self.root, |p| fs::File::create_new(p))?;
        stage.disable_cleanup(true);
        let (mut file, stage) = stage.into_parts();
        let path = stage.to_path_buf();
        let id = file_info(&file)?.0;
        let update = (|| {
            write_synced(&mut file, bytes)?;
            let ledger = self.root.join(LEDGER);
            reject_redirects(&path, "PROCESSING_PATH_REDIRECTED")?;
            reject_redirects(&ledger, "PROCESSING_PATH_REDIRECTED")?;
            check_single_link(&path, id)?;
            if let Some(owner) = &state.ledger {
                check_single_link(&ledger, file_info(owner)?.0)?;
                fs::rename(&path, ledger)?;
            } else {
                stage
                    .persist_noclobber(ledger)
                    .map_err(|error| error.error)?;
            }
            Ok(())
        })();
        if let Err(error) = update {
            let _ = self.remove_path(&path, Some(id));
            return Err(error);
        }
        state.ledger = Some(file);
        state.deferred = false;
        Ok(())
    }

    pub fn reserve(self: &Arc<Self>, bytes: u64) -> Result<CacheReservation, ReportError> {
        check_deadline(self.deadline)?;
        let mut state = self.lock()?;
        if bytes > self.remaining(&state).ok_or_else(full)? {
            return Err(full());
        }
        state.reserved += bytes;
        Ok(CacheReservation {
            quota: Arc::clone(self),
            bytes,
            ledger: LedgerHold::default(),
            paths: BTreeMap::new(),
        })
    }

    pub(crate) fn check_snapshot(&self, path: &Path, exists: bool) -> Result<(), ReportError> {
        let key = self.relative(path)?;
        let state = self.lock()?;
        match (state.entries.get(&key), exists) {
            (None, false) | (Some(Entry { pending: false, .. }), true) => Ok(()),
            (
                Some(Entry {
                    verified: Some(id), ..
                }),
                true,
            ) if file_info(&fs::File::open(path)?)?.0 == *id => Ok(()),
            (None, true) => Err(ReportError::new("PROCESSING_UNKNOWN_FILE", "快照未登记")),
            _ => Err(ReportError::new(
                "PROCESSING_WRITE_CONFLICT",
                "快照登记状态已变化",
            )),
        }
    }

    pub fn used_bytes(&self) -> Result<u64, ReportError> {
        Ok(self.lock()?.used + self.control_bytes)
    }

    pub fn write(self: &Arc<Self>, path: &Path, bytes: &[u8]) -> Result<(), ReportError> {
        self.reserve(write_reservation_bytes(bytes.len() as u64))?
            .write_immutable(path, bytes, "PROCESSING_PATH_REDIRECTED", |error| {
                Err(error.into())
            })
    }

    pub fn expired(&self) -> Result<Vec<PathBuf>, ReportError> {
        let state = self.lock()?;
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
        let state = self.lock()?;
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
        let mut state = self.lock()?;
        self.remove_entry(&mut state, path)?;
        self.save(&mut state)
    }

    fn remove_entry(&self, state: &mut State, path: &Path) -> Result<(), ReportError> {
        if state.deferred {
            return Err(full());
        }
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
        let charged = entry.charged;
        self.remove_path(path, entry.verified)?;
        state.used = state.used.saturating_sub(charged);
        state.entries_mut().remove(&relative);
        Ok(())
    }

    fn material_info(&self, path: &Path) -> Result<Option<fs::Metadata>, ReportError> {
        check_deadline(self.deadline)?;
        checked_metadata(path, "PROCESSING_PATH_REDIRECTED")
    }

    fn size(&self, path: &Path) -> Result<u64, ReportError> {
        match self.material_info(path)? {
            Some(info) if info.is_file() => Ok(info.len()),
            Some(_) => self.measure(path, None).map(|(size, _)| size),
            None => Ok(0),
        }
    }

    fn remove_path(&self, path: &Path, owner: Option<FileId>) -> Result<(), ReportError> {
        let Some(info) = self.material_info(path)? else {
            return Ok(());
        };
        if !info.is_file() {
            return Err(conflict());
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::{Foundation::GENERIC_READ, Storage::FileSystem::*};
            options
                .access_mode(GENERIC_READ | DELETE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        }
        let file = options.open(path)?;
        if crate::infra::fs::is_redirect(&file.metadata()?) {
            return Err(conflict());
        }
        if owner.is_some() && owner != Some(file_info(&file)?.0) {
            return Err(conflict());
        }
        if let Some((_, expected)) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(parse_snapshot_filename)
        {
            if daily_parsers::reader_sha256(&file)? != expected {
                return Err(ReportError::new(
                    "SNAPSHOT_HASH_MISMATCH",
                    "已登记的快照内容发生变化，保留原文件",
                ));
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::*;
            let disposition = FILE_DISPOSITION_INFO_EX {
                Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
            };
            if unsafe {
                SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FileDispositionInfoEx,
                    (&raw const disposition).cast(),
                    std::mem::size_of_val(&disposition) as u32,
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(not(windows))]
        {
            check_file(&fs::File::open(path)?, &file)?;
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

pub struct CacheReservation {
    quota: Arc<CacheQuota>,
    bytes: u64,
    ledger: LedgerHold,
    paths: BTreeMap<PathBuf, (String, Ownership)>,
}

// Registration alone never permits rollback to remove another writer's file.
enum Ownership {
    Declared,
    Owned(fs::File),
    Uninstalled,
    VerifiedExisting(fs::File),
}

impl CacheReservation {
    pub(crate) fn reserve_ledger(
        &mut self,
        inputs: &[PathBuf],
        output: &Path,
    ) -> Result<(), ReportError> {
        let output_key = self.quota.relative(output)?;
        let (directory, _) = output_key.rsplit_once('/').ok_or_else(full)?;
        let temporary = format!(
            "{directory}/{STAGE_PREFIX}{}",
            "0".repeat(STAGE_RANDOM_CHARS)
        );
        let mut additions = BTreeMap::from([(temporary, self.quota.entry(true))]);
        let reduction = serde_json::to_vec(&additions)?.len() - b"{}".len();
        for input in inputs {
            additions.insert(self.quota.relative(input)?, self.quota.entry(false));
        }
        additions.insert(output_key, self.quota.entry(true));
        let next = LedgerHold {
            unwritten: serde_json::to_vec(&additions)?.len() - 1,
            reduction,
        };
        let mut state = self.quota.lock()?;
        let current = state.ledger_len()?;
        state.with_hold(&mut self.ledger, next, |s| {
            self.quota.check_control(s, current).map(drop)
        })
    }

    pub fn track(&mut self, path: &Path) -> Result<(), ReportError> {
        self.track_paths(&[path], false)
    }

    pub(crate) fn write_immutable(
        &mut self,
        path: &Path,
        bytes: &[u8],
        redirect_code: &'static str,
        verify_existing: impl FnOnce(std::io::Error) -> Result<(), ReportError>,
    ) -> Result<(), ReportError> {
        check_deadline(self.quota.deadline)?;
        self.quota.relative(path)?;
        if self.bytes < write_reservation_bytes(bytes.len() as u64) {
            return Err(full());
        }
        let installed = write_immutable_file(
            path,
            bytes,
            redirect_code,
            |parent| self.stage_immutable(path, parent),
            verify_existing,
        )?;
        self.commit_immutable(path, installed)
    }

    fn track_immutable(&mut self, path: &Path, temporary: &Path) -> Result<(), ReportError> {
        self.track_paths(&[path, temporary], true)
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
        let mut temporary = tempfile::Builder::new()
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
        temporary.disable_cleanup(true);
        self.paths.get_mut(temporary.path()).unwrap().1 =
            Ownership::Owned(temporary.as_file().try_clone()?);
        Ok(temporary)
    }

    fn track_paths(&mut self, paths: &[&Path], immutable: bool) -> Result<(), ReportError> {
        let mut state = self.quota.lock()?;
        let mut tracked = BTreeMap::new();
        let mut next = self.ledger;
        for &path in paths {
            let key = self.quota.relative(path)?;
            if state.entries.contains_key(&key)
                || tracked.contains_key(&key)
                || path.try_exists()?
            {
                return Err(ReportError::new(
                    "PROCESSING_WRITE_CONFLICT",
                    "处理路径已经存在",
                ));
            }
            if immutable && path == paths[1] && next.reduction == 0 {
                let stage = BTreeMap::from([(&key, self.quota.entry(true))]);
                next.reduction = serde_json::to_vec(&stage)?.len() - b"{}".len();
            }
            tracked.insert(key, path);
        }
        let before = if next.unwritten == 0 {
            0
        } else {
            state.ledger_len()? - usize::from(state.entries.is_empty())
        };
        for key in tracked.keys() {
            state
                .entries_mut()
                .insert(key.clone(), self.quota.entry(true));
        }
        let saved = state.encode().and_then(|bytes| {
            next.unwritten = next.unwritten.saturating_sub(bytes.len() - before);
            state.with_hold(&mut self.ledger, next, |s| {
                self.quota.save_encoded(s, &bytes)
            })
        });
        if let Err(error) = saved {
            for key in tracked.keys() {
                state.entries_mut().remove(key);
            }
            return Err(error);
        }
        for (key, path) in tracked {
            let ownership = if immutable {
                Ownership::Uninstalled
            } else {
                Ownership::Declared
            };
            self.paths.insert(path.to_owned(), (key, ownership));
        }
        Ok(())
    }

    fn commit_immutable(
        &mut self,
        path: &Path,
        installed: ImmutableInstall,
    ) -> Result<(), ReportError> {
        self.paths.get_mut(path).unwrap().1 = match installed {
            ImmutableInstall::Created(file) => Ownership::Owned(file),
            ImmutableInstall::VerifiedExisting(file) => Ownership::VerifiedExisting(file),
        };
        self.commit_paths(&[path.to_owned()])
    }

    pub fn commit(mut self, paths: &[PathBuf]) -> Result<(), ReportError> {
        self.commit_paths(paths)
    }

    fn commit_paths(&mut self, paths: &[PathBuf]) -> Result<(), ReportError> {
        let mut total = 0u64;
        let mut retained = 0u64;
        let mut kept = Vec::with_capacity(paths.len());
        for (path, (key, ownership)) in &mut self.paths {
            let size = self.quota.size(path)?;
            let verified = match ownership {
                Ownership::Owned(file) | Ownership::VerifiedExisting(file) => {
                    Some(check_file(&fs::File::open(path)?, file)?)
                }
                Ownership::Declared if path.is_file() => {
                    let file = fs::File::open(path)?;
                    let id = file_info(&file)?.0;
                    *ownership = Ownership::Owned(file);
                    Some(id)
                }
                Ownership::Declared if path.is_dir() => None,
                _ => return Err(conflict()),
            };
            total = total.saturating_add(size);
            if paths.contains(path) {
                retained = retained.saturating_add(size);
                let pending = matches!(ownership, Ownership::VerifiedExisting(_));
                kept.push((
                    key.clone(),
                    Entry {
                        charged: size,
                        verified,
                        ..self.quota.entry(pending)
                    },
                ));
            }
        }
        if total > self.bytes || paths.iter().any(|path| !self.paths.contains_key(path)) {
            return Err(full());
        }
        let mut state = self.quota.lock()?;
        for (path, (key, ownership)) in &self.paths {
            if !paths.contains(path) {
                let Ownership::Owned(file) = ownership else {
                    return Err(conflict());
                };
                self.quota.remove_path(path, Some(file_info(file)?.0))?;
                state.entries_mut().remove(key);
            }
        }
        state.entries_mut().extend(kept);
        let mut next = self.ledger;
        if next.unwritten == 0 {
            next = LedgerHold::default();
        } else {
            next.unwritten += next.reduction;
        }
        if let Err(error) = state.with_hold(&mut self.ledger, next, |s| self.quota.save(s)) {
            for path in paths {
                let key = &self.paths[path].0;
                *state.entries_mut().get_mut(key).unwrap() = self.quota.entry(true);
            }
            return Err(error);
        }
        state.used = state.used.saturating_add(retained);
        state.reserved -= retained;
        self.bytes -= retained;
        self.paths.clear();
        Ok(())
    }

    pub(crate) fn shrink_to(&mut self, bytes: u64) -> Result<(), ReportError> {
        let release = self.bytes.checked_sub(bytes).ok_or_else(full)?;
        self.quota.lock()?.reserved -= release;
        self.bytes = bytes;
        Ok(())
    }
}

impl Drop for CacheReservation {
    fn drop(&mut self) {
        let Ok(mut state) = self.quota.lock() else {
            return;
        };
        state.reserved -= self.bytes;
        state.replace_hold(self.ledger, LedgerHold::default());
        if self.paths.is_empty() {
            return;
        }
        for (path, (key, ownership)) in &self.paths {
            let forget = match ownership {
                Ownership::Uninstalled => true,
                Ownership::Declared => matches!(path.try_exists(), Ok(false)),
                Ownership::VerifiedExisting(_) => false,
                Ownership::Owned(file) => file_info(file)
                    .is_ok_and(|(id, _)| self.quota.remove_path(path, Some(id)).is_ok()),
            };
            if forget {
                state.entries_mut().remove(key);
                continue;
            }
            // Keep verified files and failed cleanups pending and charged.
            if let Some(entry) = state.entries_mut().get_mut(key) {
                entry.pending = true;
            }
            let size = self.quota.size(path).unwrap_or(self.bytes);
            state.used = state.used.saturating_add(size);
        }
        let _ = self.quota.save(&mut state);
    }
}

pub(crate) const fn write_reservation_bytes(bytes: u64) -> u64 {
    // The staged and installed names may coexist until the temporary handle closes.
    bytes.saturating_mul(2)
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
    fn cold_lock_is_charged_from_the_live_file() {
        let dir = tempfile::tempdir().unwrap();
        let s = ProcessingSession::acquire(
            dir.path(),
            Utc::now(),
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap();
        let lock = fs::read_dir(&s.quota.root)
            .unwrap()
            .flatten()
            .find(|file| is_lock_filename(&file.file_name().to_string_lossy()))
            .unwrap();
        let size = fs::File::open(lock.path())
            .unwrap()
            .metadata()
            .unwrap()
            .len();
        assert_eq!(size, 1);
        assert_eq!(s.quota.lock().unwrap().other_controls, size);
    }

    #[test]
    fn ordinary_registration_cannot_displace_a_linked_response() {
        for short in [1, 0] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let quota = open(root);
            let run = |id: &str| format!("snapshots/{}", id.repeat(32));
            let key = |id: &str, kind: &str| {
                format!(
                    "{}/{kind}-{}.json",
                    run(id),
                    crate::infra::json::digest(CONTENT)
                )
            };
            let response = key("a", "model-response");
            let ordinary = key("b", "personal-input");
            let mut entries = BTreeMap::from([
                (response.clone(), quota.entry(true)),
                (ordinary.clone(), quota.entry(true)),
                (format!("{}/.tmp000000", run("a")), quota.entry(true)),
                (format!("{}/.tmp000000", run("b")), quota.entry(true)),
            ]);
            let pending = serde_json::to_vec(&entries).unwrap().len();
            entries.remove(&format!("{}/.tmp000000", run("a")));
            entries.get_mut(&response).unwrap().pending = false;
            let committed = serde_json::to_vec(&entries).unwrap().len();
            fs::write(root.join(NEXT), vec![0; 8192 - pending - committed + short]).unwrap();
            let dest = root.join(response);
            let other = root.join(ordinary);
            let mut a = quota.reserve(128).unwrap();
            a.reserve_ledger(&[], &dest).unwrap();
            let mut b = quota.reserve(128).unwrap();
            let link = |r: &mut CacheReservation, path: &Path| {
                write_immutable_file(
                    path,
                    CONTENT,
                    "SNAPSHOT_PATH_REDIRECTED",
                    |parent| r.stage_immutable(path, parent),
                    |_| panic!(),
                )
            };
            let installed = link(&mut a, &dest).unwrap();
            let competing = link(&mut b, &other);
            a.commit_immutable(&dest, installed).unwrap();
            assert_eq!(fs::read(&dest).unwrap(), CONTENT);
            if short == 0 {
                b.commit_immutable(&other, competing.unwrap()).unwrap();
                assert_eq!(fs::read(&other).unwrap(), CONTENT);
            } else {
                assert_eq!(competing.err().unwrap().code, "PROCESSING_CACHE_FULL");
                assert!(!other.exists());
            }
        }
    }

    #[test]
    fn recovery_defers_only_a_rewrite_that_would_overfill_the_control_pool() {
        use crate::snapshots::SnapshotStore;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let q = open(root);
        let run = "a".repeat(32);
        let store =
            SnapshotStore::with_quota(root.join(SNAPSHOTS_SUBDIR), 24_576, q.clone()).unwrap();
        let saved = store.put_bytes(&run, "model-response", CONTENT).unwrap();
        drop((store, q));
        let mut entries: BTreeMap<String, Entry> =
            serde_json::from_slice(&fs::read(root.join(LEDGER)).unwrap()).unwrap();
        let response = format!("snapshots/{}", saved.path);
        let pending = entries.get_mut(&response).unwrap();
        pending.pending = true;
        let created = pending.created;
        let reduced = serde_json::to_vec(&entries).unwrap();
        entries.insert(
            format!("snapshots/{run}/.tmp123456"),
            Entry {
                created,
                pending: true,
                charged: 0,
                verified: None,
            },
        );
        let old = serde_json::to_vec(&entries).unwrap();
        fs::write(root.join(LEDGER), &old).unwrap();
        let free = 8192 - old.len();
        for short in [1, 0] {
            let leftover = vec![0; free - reduced.len() + short];
            fs::write(root.join(NEXT), &leftover).unwrap();
            let q = open(root);
            let store =
                SnapshotStore::with_quota(root.join(SNAPSHOTS_SUBDIR), 24_576, q.clone()).unwrap();
            assert_eq!(store.read_bytes(&saved).unwrap(), CONTENT);
            assert_eq!(
                store.put_bytes(&run, "model-response", CONTENT).unwrap(),
                saved
            );
            assert_eq!(
                store.put_bytes(&run, "input", b"new").unwrap_err().code,
                "PROCESSING_CACHE_FULL"
            );
            assert_eq!(fs::read(root.join(NEXT)).unwrap(), leftover);
            assert_eq!(
                fs::read(root.join(LEDGER)).unwrap(),
                if short == 1 { &old } else { &reduced }.as_slice()
            );
        }
    }

    #[test]
    fn ordinary_next_preserves_ledger_identity_but_links_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ledger = root.join(LEDGER);
        let next = root.join(NEXT);
        open(root).write(&root.join("kept"), CONTENT).unwrap();
        let original = fs::File::open(&ledger).unwrap();
        let before = fs::read(&ledger).unwrap();
        fs::write(&next, b"partial").unwrap();
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::File::options()
                .read(true)
                .share_mode(0)
                .open(&next)
                .unwrap()
        };
        for _ in 0..2 {
            drop(open(root));
            assert_eq!(fs::read(&ledger).unwrap(), before);
            assert_eq!(
                file_info(&fs::File::open(&ledger).unwrap()).unwrap(),
                file_info(&original).unwrap()
            );
        }
        #[cfg(windows)]
        drop(held);
        fs::hard_link(&next, root.join(".cache-ledger.next-123456")).unwrap();
        let result = CacheQuota::open(
            root,
            Utc::now(),
            Instant::now() + Duration::from_secs(10),
            32_768,
            8192,
        );
        assert_eq!(result.err().unwrap().code, "PROCESSING_WRITE_CONFLICT");
        assert_eq!(fs::read(&next).unwrap(), b"partial");
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_unverified_stage_does_not_block_an_existing_response() {
        use crate::snapshots::SnapshotStore;
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let now = Utc::now();
        let acquire = |day| {
            ProcessingSession::at(
                root,
                now + chrono::Duration::days(day),
                Instant::now() + Duration::from_secs(10),
                32_768,
                8192,
                Duration::ZERO,
            )
            .unwrap()
        };
        let run = "a".repeat(32);
        let s = acquire(0);
        let store = SnapshotStore::with_quota(s.snapshots_dir(), 24_576, s.quota.clone()).unwrap();
        let saved = store.put_bytes(&run, "model-response", CONTENT).unwrap();
        let stage = s.snapshots_dir().join(&run).join(".tmp012AbC");
        let interrupted = pending_ledger(&s.quota, &stage.with_file_name("absent.json"), &stage);
        drop((store, s));
        fs::write(root.join(LEDGER), interrupted).unwrap();
        fs::write(&stage, b"unfinished").unwrap();
        let hold = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&stage)
            .unwrap();
        let s = acquire(1);
        let store = SnapshotStore::with_quota(s.snapshots_dir(), 24_576, s.quota.clone()).unwrap();
        assert_eq!(store.read_bytes(&saved).unwrap(), CONTENT);
        assert_eq!(
            store.put_bytes(&run, "model-response", CONTENT).unwrap(),
            saved
        );
        assert_eq!(
            s.quota.used_bytes().unwrap(),
            8192 + CONTENT.len() as u64 + 10
        );
        drop((store, s, hold));
        let s = acquire(8);
        s.prune_snapshots().unwrap();
        assert_eq!(fs::read(&stage).unwrap(), b"unfinished");
        assert_eq!(s.quota.used_bytes().unwrap(), 8202);
        assert_eq!(
            s.quota.remove(&stage).unwrap_err().code,
            "PROCESSING_WRITE_CONFLICT"
        );
    }

    #[test]
    fn only_root_ledger_stages_with_the_exact_ascii_suffix_are_controls() {
        assert!(control(".cache-ledger.next-0aZ123"));
        assert_eq!(control(".CACHE-LEDGER.NEXT-0aZ123"), cfg!(windows));
        for key in [
            ".tmp0aZ123",
            "snapshots/.cache-ledger.next-0aZ123",
            ".cache-ledger.next-0aZ12",
            ".cache-ledger.next-0aZ1234",
            ".cache-ledger.next-0aZ12_",
            ".cache-ledger.next-0aZ1é",
        ] {
            assert!(!control(key), "{key}");
        }
    }

    #[test]
    fn control_pool_counts_the_current_ledger_and_preserved_stages_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let control = 8192;
        let ledger = root.join(LEDGER);
        let next = root.join(NEXT);
        open(root).write(&root.join("first"), b"old").unwrap();
        let initial = fs::read(&ledger).unwrap();
        let recovery = root.join(".cache-ledger.next-ABC123");
        fs::write(&recovery, b"stage").unwrap();
        fs::write(&next, vec![1; control - initial.len() - 5]).unwrap();
        let q = open(root);
        let failed = q.write(&root.join("another"), CONTENT);
        assert_eq!(failed.unwrap_err().code, "PROCESSING_CACHE_FULL");
        assert_eq!(fs::read(&ledger).unwrap(), initial);
        assert!(!root.join("another").exists());
        assert_eq!(fs::read(recovery).unwrap(), b"stage");
        drop(q);
        assert_eq!(open(root).used_bytes().unwrap(), 8195);
    }

    #[test]
    fn response_preflight_reserves_the_pending_and_committed_ledger_at_the_exact_limit() {
        use crate::snapshots::SnapshotStore;
        let now = DateTime::from_timestamp(1_798_000_000, 0).unwrap();
        let run = "b".repeat(32);
        let control = 8192;
        let key = |kind: &str| format!("snapshots/{run}/{kind}-{}.json", "0".repeat(64));
        let entry = |pending| serde_json::json!({"created":now,"pending":pending});
        let mut entries = BTreeMap::from([
            (key("model-request"), entry(false)),
            (key("model-plan"), entry(false)),
            (key("model-response"), entry(false)),
        ]);
        let committed = serde_json::to_vec(&entries).unwrap().len();
        entries.insert(key("model-response"), entry(true));
        entries.insert(format!("snapshots/{run}/.tmp123456"), entry(true));
        let pending = serde_json::to_vec(&entries).unwrap().len();
        for short in [1, 0] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let next = root.join(NEXT);
            let leftover = vec![0; control - pending - committed + short];
            fs::write(&next, &leftover).unwrap();
            let acquire = || {
                Arc::new(
                    CacheQuota::open(
                        root,
                        now,
                        Instant::now() + Duration::from_secs(10),
                        4 << 20,
                        control as u64,
                    )
                    .unwrap(),
                )
            };
            let q = acquire();
            let store =
                SnapshotStore::with_quota(root.join(SNAPSHOTS_SUBDIR), 4 << 20, q.clone()).unwrap();
            let mut prepared = false;
            let stage = store.stage_model(&run, b"request", b"plan", || {
                prepared = true;
                Ok(())
            });
            assert_eq!(prepared, short == 0);
            if short != 0 {
                assert_eq!(stage.err().unwrap().code, "PROCESSING_CACHE_FULL");
                assert_eq!(fs::read(root.join(LEDGER)).unwrap(), b"{}");
                continue;
            }
            let stage = stage.unwrap();
            assert_eq!(stage.verified_request().unwrap(), b"request");
            let response = stage.save_response(CONTENT).unwrap();
            assert_eq!(fs::read(&next).unwrap(), leftover);
            assert_eq!(fs::read(root.join(LEDGER)).unwrap().len(), committed);
            drop((store, q));
            let reopened =
                SnapshotStore::with_quota(root.join(SNAPSHOTS_SUBDIR), 4 << 20, acquire()).unwrap();
            assert_eq!(reopened.read_bytes(&response).unwrap(), CONTENT);
        }
    }

    #[test]
    fn outstanding_responses_keep_their_control_space_until_registration() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let quota = open(root);
        let names = ["a", "b"].map(|c| {
            format!(
                "snapshots/{}/model-response-{}.json",
                c.repeat(32),
                "0".repeat(64)
            )
        });
        let temps = names
            .each_ref()
            .map(|name| format!("{}/.tmp123456", name.rsplit_once('/').unwrap().0));
        let pending = BTreeMap::from([
            (&names[0], quota.entry(true)),
            (&temps[0], quota.entry(true)),
            (&names[1], quota.entry(true)),
            (&temps[1], quota.entry(true)),
        ]);
        let mut after = pending;
        let mut free = 8192 - serde_json::to_vec(&after).unwrap().len();
        after.remove(&temps[0]);
        after.get_mut(&names[0]).unwrap().pending = false;
        free -= serde_json::to_vec(&after).unwrap().len();
        let next = root.join(NEXT);
        let fill = |n| fs::write(&next, vec![1; n]).unwrap();
        fill(free + 1);
        let mut a = quota.reserve(64).unwrap();
        a.reserve_ledger(&[], &root.join(&names[0])).unwrap();
        let mut b = quota.reserve(64).unwrap();
        assert_eq!(
            b.reserve_ledger(&[], &root.join(&names[1]))
                .unwrap_err()
                .code,
            "PROCESSING_CACHE_FULL"
        );
        fill(free);
        b.reserve_ledger(&[], &root.join(&names[1])).unwrap();
        a.track_immutable(&root.join(&names[0]), &root.join(&temps[0]))
            .unwrap();
        fill(free + 1);
        let register = |held: &mut CacheReservation| {
            held.track_immutable(&root.join(&names[1]), &root.join(&temps[1]))
        };
        let before = fs::read(root.join(LEDGER)).unwrap();
        assert_eq!(register(&mut b).unwrap_err().code, "PROCESSING_CACHE_FULL");
        assert_eq!(fs::read(root.join(LEDGER)).unwrap(), before);
        fill(free);
        register(&mut b).unwrap();
    }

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

    // 保存中断时确已落盘的登记。正常释放配额和文件句柄，重开前再写回当时的字节。
    fn pending_ledger(quota: &Arc<CacheQuota>, target: &Path, stage: &Path) -> Vec<u8> {
        let mut reservation = quota.reserve(128).unwrap();
        reservation.track_immutable(target, stage).unwrap();
        fs::read(quota.root.join(LEDGER)).unwrap()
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
        let path = folder.join(format!(
            "model-request-{}.json",
            crate::infra::json::digest(CONTENT)
        ));
        let temporary = folder.join(".tmp0aZ123");
        let interrupted = pending_ledger(&session.quota, &path, &temporary);
        assert_eq!(interrupted.len(), 286);
        drop(session);
        fs::write(dir.path().join(LEDGER), interrupted).unwrap();
        fs::write(&temporary, CONTENT).unwrap();
        fs::hard_link(&temporary, &path).unwrap();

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
    fn mismatched_pending_links_are_not_recovered_as_owned() {
        for (name, bytes) in [
            (".tmp123456", b"unverified".as_slice()),
            (".tmp0aZ12", CONTENT),
            (".tmp0aZ1234", CONTENT),
            (".tmp0aZ12_", CONTENT),
            (".tmp0aZ1é", CONTENT),
            (".TMP0aZ123", CONTENT),
            (".cache-ledger.next-0aZ123", CONTENT),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let quota = open(dir.path());
            let root = quota.root.join("snapshots");
            fs::create_dir(&root).unwrap();
            let path = root.join(format!(
                "input-{}.json",
                crate::infra::json::digest(CONTENT)
            ));
            let temporary = root.join(name);
            let interrupted = pending_ledger(&quota, &path, &temporary);
            drop(quota);
            fs::write(dir.path().join(LEDGER), interrupted).unwrap();
            fs::write(&temporary, bytes).unwrap();
            fs::hard_link(&temporary, &path).unwrap();
            let reopened = open(dir.path());
            assert_eq!(
                reopened.remove(&temporary).unwrap_err().code,
                "PROCESSING_WRITE_CONFLICT",
                "{name}"
            );
            assert_eq!(
                reopened.check_snapshot(&path, true).unwrap_err().code,
                "PROCESSING_WRITE_CONFLICT",
                "{name}"
            );
            assert_eq!(fs::read(&temporary).unwrap(), bytes);
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn response_reservation_counts_recovered_entries_and_excludes_failed_registrations() {
        let now = DateTime::from_timestamp(1_798_000_000, 123_456_789).unwrap();
        let entry = |pending| Entry {
            created: now,
            pending,
            charged: 0,
            verified: None,
        };
        let hashed = format!(
            "恢复记录/input-{}.json",
            crate::infra::json::digest(CONTENT)
        );
        for (existing, pending) in [
            ("恢复记录.json", true),
            (hashed.as_str(), true),
            (hashed.as_str(), false),
        ] {
            let response = "snapshots/response.json";
            let peak = serde_json::to_vec(&BTreeMap::from([
                (existing, entry(pending)),
                (response, entry(true)),
                ("snapshots/.tmp000000", entry(true)),
            ]))
            .unwrap()
            .len() as u64;

            for limit in [peak - 1, peak] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                let ledger =
                    serde_json::to_vec(&BTreeMap::from([(existing, entry(pending))])).unwrap();
                fs::write(root.join(".cache-ledger.json"), &ledger).unwrap();
                fs::create_dir_all(root.join(existing).parent().unwrap()).unwrap();
                fs::write(root.join(existing), CONTENT).unwrap();
                let session = ProcessingSession::at(
                    root,
                    now,
                    Instant::now() + Duration::from_secs(30),
                    32_768,
                    limit * 4,
                    Duration::ZERO,
                )
                .unwrap();
                let quota = &session.quota;
                assert_eq!(quota.lock().unwrap().entries[existing].pending, pending);
                let check = || {
                    let mut held = quota.reserve(16).unwrap();
                    let result = held.reserve_ledger(&[], &root.join(response));
                    if limit < peak {
                        assert_eq!(result.unwrap_err().code, "PROCESSING_CACHE_FULL");
                    } else {
                        result.unwrap();
                    }
                };
                check();
                let blocker = root.join(".cache-ledger.next");
                fs::create_dir(&blocker).unwrap();
                let mut failed = quota.reserve(32).unwrap();
                assert_eq!(
                    failed.track(&root.join("other")).unwrap_err().code,
                    "IO_FAILED"
                );
                drop(failed);
                fs::remove_dir(blocker).unwrap();
                check();
                assert_eq!(fs::read(root.join(".cache-ledger.json")).unwrap(), ledger);
                assert_eq!(fs::read(root.join(existing)).unwrap(), CONTENT);
            }
        }
    }

    #[test]
    fn a_replaced_stage_is_not_installed_at_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let quota = open(dir.path());
        let path = quota.root.join("snapshot.json");
        let saved = quota.root.join("saved");
        let mut stage = PathBuf::new();
        let result = install_snapshot(
            &quota,
            &path,
            |temporary| {
                stage = temporary.to_owned();
                fs::rename(temporary, &saved)?;
                fs::write(temporary, b"external")?;
                Ok(())
            },
            |_| panic!(),
        );
        assert!(result.is_err());
        assert!(!path.exists());
        assert_eq!(fs::read(&stage).unwrap(), b"external");
        assert!(quota.remove(&stage).is_err());
    }

    #[test]
    fn ledger_replacement_cannot_be_overwritten_by_a_stale_session() {
        let dir = tempfile::tempdir().unwrap();
        let quota = open(dir.path());
        let path = dir.path().join(LEDGER);
        fs::rename(&path, dir.path().join("saved")).unwrap();
        fs::write(&path, b"new owner").unwrap();
        assert_eq!(
            quota
                .write(&dir.path().join("item"), CONTENT)
                .unwrap_err()
                .code,
            "PROCESSING_WRITE_CONFLICT"
        );
        assert_eq!(fs::read(&path).unwrap(), b"new owner");
        assert!(!dir.path().join(NEXT).exists());
    }

    #[test]
    fn identical_replacement_is_not_owned_by_the_failed_install() {
        let dir = tempfile::tempdir().unwrap();
        let quota = open(dir.path());
        let path = quota.root.join("snapshot.json");
        let mut held = quota.reserve(128).unwrap();
        let installed = write_immutable_file(
            &path,
            CONTENT,
            "SNAPSHOT_PATH_REDIRECTED",
            |parent| held.stage_immutable(&path, parent),
            |_| panic!(),
        )
        .unwrap();
        fs::rename(&path, quota.root.join("saved")).unwrap();
        fs::write(&path, CONTENT).unwrap();
        fs::create_dir(quota.root.join(".cache-ledger.next")).unwrap();
        assert!(held.commit_immutable(&path, installed).is_err());
        drop(held);
        assert_eq!(fs::read(&path).unwrap(), CONTENT);
        assert!(quota.remove(&path).is_err());
    }

    #[test]
    fn recovered_matching_bytes_allow_reuse_but_not_automatic_removal() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let run = "c".repeat(32);
        let path = format!("{run}/input-{}.json", crate::infra::json::digest(CONTENT));
        let acquire = |days| {
            ProcessingSession::at(
                dir.path(),
                now + chrono::Duration::days(days),
                Instant::now() + Duration::from_secs(30),
                32_768,
                8192,
                Duration::ZERO,
            )
            .unwrap()
        };
        let s = acquire(0);
        let file = s.snapshots_dir().join(&path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let interrupted = pending_ledger(&s.quota, &file, &file.with_file_name(".tmp123456"));
        drop(s);
        fs::write(dir.path().join(LEDGER), interrupted).unwrap();
        fs::write(&file, CONTENT).unwrap();
        for days in [8, 9] {
            let s = acquire(days);
            s.prune_snapshots().unwrap();
            assert_eq!(fs::read(&file).unwrap(), CONTENT);
            let store = crate::snapshots::SnapshotStore::with_quota(
                s.snapshots_dir(),
                24_576,
                s.quota.clone(),
            )
            .unwrap();
            assert_eq!(store.put_bytes(&run, "input", CONTENT).unwrap().path, path);
            assert!(s.quota.remove(&file).is_err());
            assert_eq!(s.quota.used_bytes().unwrap(), 8192 + CONTENT.len() as u64);
        }
    }

    #[test]
    fn unproven_temporary_is_not_adopted_after_a_failed_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let acquire = |time| {
            ProcessingSession::at(
                dir.path(),
                time,
                Instant::now() + Duration::from_secs(30),
                32_768,
                8192,
                Duration::ZERO,
            )
            .unwrap()
        };
        let session = acquire(now);
        let folder = session.snapshots_dir().join("a".repeat(32));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(format!(
            "input-{}.json",
            crate::infra::json::digest(CONTENT)
        ));
        let stage = folder.join(".tmp123456");
        let mut held = session.quota.reserve(128).unwrap();
        held.track_immutable(&path, &stage).unwrap();
        fs::write(&stage, b"foreign").unwrap();
        let blocker = dir.path().join(".cache-ledger.next");
        fs::create_dir(&blocker).unwrap();
        drop(held);
        fs::remove_dir(blocker).unwrap();
        drop(session);
        for days in [8, 9] {
            let recovered = acquire(now + chrono::Duration::days(days));
            recovered.prune_snapshots().unwrap();
            assert_eq!(fs::read(&stage).unwrap(), b"foreign");
            assert!(recovered.quota.remove(&stage).is_err());
            assert_eq!(recovered.quota.used_bytes().unwrap(), 8199);
        }
    }

    #[test]
    fn empty_ledger_reservation_accounts_for_the_first_separator() {
        let now = Utc::now();
        let key = format!(
            "snapshots/{}/model-response-{}.json",
            "a".repeat(32),
            "b".repeat(64)
        );
        let temp = format!("snapshots/{}/.tmp123456", "a".repeat(32));
        let pending = || Entry {
            created: now,
            pending: true,
            charged: 0,
            verified: None,
        };
        let peak = serde_json::to_vec(&BTreeMap::from([
            (&*key, pending()),
            (&*temp, pending()),
            ("other", pending()),
        ]))
        .unwrap()
        .len() as u64;
        for limit in [peak - 1, peak] {
            let dir = tempfile::tempdir().unwrap();
            let s = ProcessingSession::at(
                dir.path(),
                now,
                Instant::now() + Duration::from_secs(30),
                32_768,
                4 * limit,
                Duration::ZERO,
            )
            .unwrap();
            let mut held = s.quota.reserve(128).unwrap();
            let path = s.quota.root.join(&key);
            held.reserve_ledger(&[], &path).unwrap();
            let mut other = s.quota.reserve(128).unwrap();
            assert_eq!(
                other.track(&s.quota.root.join("other")).is_ok(),
                limit == peak
            );
            held.track_immutable(&path, &s.quota.root.join(&temp))
                .unwrap();
        }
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
