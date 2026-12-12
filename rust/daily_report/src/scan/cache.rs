use crate::{
    infra::{json::valid_hash, locking::ReportLock, sqlite::open_read_only},
    types::SCAN_CACHE_FILENAME,
    ReportError,
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

mod records;
mod storage;
#[cfg(test)]
mod tests;
mod types;

use records::{read_negative, read_parse};
use storage::{refresh_timeout, sql};
pub use types::*;

pub const CACHE_FILENAME: &str = SCAN_CACHE_FILENAME;
const MAX_CACHE_BYTES: u64 = 1 << 30;
const LOCK_SCOPE: &str = "scan-cache-v4";

pub struct ScanCache {
    // Close SQLite before releasing the filesystem lock.
    connection: Option<Connection>,
    deadline: Instant,
    _lock: ReportLock,
    path: PathBuf,
    session: Arc<()>,
    snapshot_access: HashMap<String, i64>,
    max_bytes: u64,
}

impl ScanCache {
    pub(crate) fn check_existing(path: &Path) -> Result<(), ReportError> {
        let connection = open_read_only(
            path,
            std::time::Duration::from_secs(5),
            "HEALTH_PATH_REDIRECTED",
            "HEALTH_DB_MISSING",
        )?;
        if !crate::infra::sqlite::quick_check(&connection) {
            return Err(invalid("扫描缓存完整性检查失败"));
        }
        storage::verify_schema(&connection)
    }

    pub fn open(cache_dir: &Path, deadline: Instant) -> Result<Self, ReportError> {
        let path = std::path::absolute(cache_dir)?.join(CACHE_FILENAME);
        check_time(deadline)?;
        crate::infra::fs::reject_redirects(&path, storage::REDIRECTED)?;
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .min(MAX_BUSY_WAIT);
        let lock = ReportLock::acquire(&path, LOCK_SCOPE, wait)?;
        check_time(deadline)?;
        let exists = path.try_exists()?;
        storage::check_paths(&path, !exists)?;
        let connection = if exists {
            Some(storage::open_verified(
                &path,
                OpenFlags::SQLITE_OPEN_READ_ONLY,
                deadline,
            )?)
        } else {
            None
        };
        check_time(deadline)?;
        Ok(Self {
            connection,
            deadline,
            _lock: lock,
            path,
            session: Arc::new(()),
            snapshot_access: HashMap::new(),
            max_bytes: MAX_CACHE_BYTES,
        })
    }

    /// Explicitly initialize an empty cache for doctor. Normal scans initialize with their first batch.
    pub fn initialize(self) -> Result<(), ReportError> {
        check_time(self.deadline)?;
        if self.connection.is_some() {
            return Ok(());
        }
        self.commit_prepared(
            PreparedBatch::default(),
            chrono::Utc::now().timestamp_millis(),
        )
    }

    pub fn lookup<'a>(
        &self,
        queries: impl IntoIterator<Item = &'a CacheQuery>,
    ) -> Result<CacheHits, ReportError> {
        let deadline = self.deadline;
        check_time(deadline)?;
        let mut hits = CacheHits {
            session: Some(Arc::clone(&self.session)),
            ..CacheHits::default()
        };
        let queries = queries.into_iter();
        let mut wanted = HashMap::with_capacity(queries.size_hint().0);
        for query in queries {
            check_time(deadline)?;
            if !query.valid()
                || wanted
                    .insert(&query.key, &query.pdf_window)
                    .is_some_and(|seen| seen != &query.pdf_window)
            {
                return Err(invalid("查询键或 PDF 页窗口无效"));
            }
        }
        let Some(connection) = self.connection.as_ref() else {
            return Ok(hits);
        };
        let keys: Vec<_> = wanted.keys().copied().collect();
        for chunk in keys.chunks(256) {
            storage::read_batch(connection, deadline, chunk, |row| {
                use std::collections::hash_map::Entry;
                let key = storage::row_key(row)?;
                let parsed = row.get::<_, bool>(10)?;
                let window = wanted[&key].as_ref();
                let value = if parsed {
                    read_parse(row, &key, window)?.map(CacheValue::Parsed)
                } else if let Some(window) = window {
                    read_negative(row, &key, window)?.map(CacheValue::Negative)
                } else {
                    None
                };
                if let Some(value) = value {
                    match hits.entries.entry(key) {
                        Entry::Vacant(slot) => {
                            slot.insert(Hit {
                                record_sha256: row.get(4)?,
                                last_access_day: row.get(5)?,
                                parsed,
                                value: Some(value),
                            });
                        }
                        // Ambiguous outcomes require a reparse.
                        Entry::Occupied(slot) => {
                            slot.remove();
                        }
                    }
                }
                Ok(())
            })?;
        }
        check_time(deadline)?;
        Ok(hits)
    }

    pub(super) fn read_snapshot(
        &self,
        snapshot_key: &str,
    ) -> Result<Option<StoredSnapshot>, ReportError> {
        let deadline = self.deadline;
        check_time(deadline)?;
        if !valid_hash(snapshot_key) {
            return Err(invalid("快照键无效"));
        }
        let Some(connection) = self.connection.as_ref() else {
            return Ok(None);
        };
        storage::read_snapshot(connection, deadline, snapshot_key)
    }

    pub(super) fn accept_snapshot<'a>(
        &mut self,
        key: &str,
        snapshot: &StoredSnapshot,
        hits: &CacheHits,
        mut expected: impl Iterator<Item = (&'a CacheKey, bool)>,
    ) -> Result<bool, ReportError> {
        self.verify_hits(hits)?;
        for bound in &snapshot.references {
            check_time(self.deadline)?;
            if expected.next() != Some((bound.reference.key(), bound.reference.is_parse()))
                || hits
                    .proof(&bound.reference)
                    .is_none_or(|hit| hit.record_sha256 != bound.record_sha256)
            {
                return Ok(false);
            }
        }
        if expected.next().is_some() {
            return Ok(false);
        }
        self.snapshot_access
            .insert(key.to_owned(), snapshot.access_day);
        Ok(true)
    }

    /// Consume the lock holder, so a finished or timed-out scan cannot publish later.
    pub fn commit(self, batch: CacheBatch) -> Result<(), ReportError> {
        self.commit_at(batch, chrono::Utc::now().timestamp_millis())
    }

    fn commit_at(self, batch: CacheBatch, now_ms: i64) -> Result<(), ReportError> {
        let deadline = self.deadline;
        check_time(deadline)?;
        self.verify_hits(&batch.hits)?;
        let day = now_ms.div_euclid(86_400_000);
        let has_entries = !batch.parsed.is_empty() || !batch.negatives.is_empty();
        let touch = batch
            .hits
            .entries
            .values()
            .any(|hit| hit.last_access_day < day)
            || self.snapshot_access.values().any(|access| *access < day);
        if !has_entries && !touch {
            return Ok(());
        }
        self.commit_prepared(PreparedBatch::new(batch, deadline)?, now_ms)
    }

    fn commit_prepared(mut self, batch: PreparedBatch, now_ms: i64) -> Result<(), ReportError> {
        let deadline = self.deadline;
        // Release the reader before opening the writer. Only the first write creates the file.
        let installed = if self.connection.take().is_none() {
            Some(storage::install_empty(
                &self.path,
                self.max_bytes,
                deadline,
            )?)
        } else {
            storage::check_paths(&self.path, false)?;
            None
        };
        let mut connection =
            storage::open_verified(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE, deadline)?;
        let day = now_ms.div_euclid(86_400_000);
        refresh_timeout(&connection, deadline)?;
        storage::checkpoint_if_needed(&connection, &self.path, self.max_bytes / 2, deadline)?;
        let tx = sql(
            deadline,
            connection.transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        if installed.is_some() && batch.entries.is_empty() {
            sql(
                deadline,
                tx.pragma_update(None, "application_id", storage::APPLICATION_ID),
            )?;
        }
        storage::write_entries(&tx, deadline, &batch.hits, batch.entries, day, now_ms)?;
        storage::touch_snapshots(&tx, &self.snapshot_access, day, deadline)?;
        if let Some(snapshot) = batch.snapshot {
            storage::write_snapshot(&tx, deadline, snapshot, day, now_ms)?;
        }
        storage::evict(&tx, &self.path, self.max_bytes, deadline)?;
        refresh_timeout(&tx, deadline)?;
        sql(deadline, tx.commit())?;
        storage::checkpoint_if_needed(&connection, &self.path, self.max_bytes, deadline)
    }

    /// Cache integrity probe. A missing database is an empty, rebuildable cache.
    pub fn check(cache_dir: &Path, deadline: Instant) -> Result<(), ReportError> {
        let path = std::path::absolute(cache_dir)?.join(CACHE_FILENAME);
        check_time(deadline)?;
        let exists = path.try_exists()?;
        storage::check_paths(&path, !exists)?;
        check_time(deadline)?;
        if !exists {
            return Ok(());
        }
        let connection = storage::open_verified(&path, OpenFlags::SQLITE_OPEN_READ_ONLY, deadline)?;
        if !storage::check_integrity(&connection, deadline)?
            || storage::disk_len(&path)? > MAX_CACHE_BYTES
        {
            return Err(invalid("扫描缓存完整性或大小检查失败"));
        }
        check_time(deadline)
    }

    pub fn cleanup(&mut self) -> Result<(), ReportError> {
        let deadline = self.deadline;
        check_time(deadline)?;
        if self.connection.is_none() {
            return Ok(());
        }
        self.session = Arc::new(());
        self.snapshot_access.clear();
        storage::check_paths(&self.path, false)?;
        let mut connection =
            storage::open_verified(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE, deadline)?;
        storage::checkpoint_if_needed(&connection, &self.path, self.max_bytes, deadline)?;
        refresh_timeout(&connection, deadline)?;
        let tx = sql(
            deadline,
            connection.transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        storage::prune_snapshots(&tx, deadline)?;
        storage::evict(&tx, &self.path, self.max_bytes, deadline)?;
        refresh_timeout(&tx, deadline)?;
        sql(deadline, tx.commit())?;
        storage::checkpoint_if_needed(&connection, &self.path, self.max_bytes, deadline)?;
        Ok(())
    }

    fn verify_hits(&self, hits: &CacheHits) -> Result<(), ReportError> {
        if hits
            .session
            .as_ref()
            .is_some_and(|session| !Arc::ptr_eq(session, &self.session))
        {
            return Err(invalid("查询结果属于另一个扫描会话"));
        }
        Ok(())
    }
}
