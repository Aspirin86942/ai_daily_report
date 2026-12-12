use super::records::snapshot_hash;
use super::types::{
    check_time, invalid, BoundReference, CacheHits, CacheKey, EncodedEntry, EncodedSnapshot,
    StoredSnapshot, MAX_BUSY_WAIT, MAX_CONTENT_BYTES, MAX_RECORD_BYTES, MAX_SNAPSHOT_BYTES,
};
use crate::{
    infra::fs::{
        immutable_file_info, pin_file, reject_redirects, temporary_file, write_immutable_file,
        ImmutableInstall,
    },
    ReportError,
};
use rusqlite::{
    config::DbConfig, params, params_from_iter, Connection, ErrorCode, OpenFlags,
    OptionalExtension, Row, Transaction,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Instant,
};

pub(super) const SCHEMA: &str = include_str!("schema.sql");
pub(super) const APPLICATION_ID: i64 = 0x4144_5343;
pub(super) const REDIRECTED: &str = "SCAN_CACHE_PATH_REDIRECTED";
const LOOKUP_COLUMNS: &str =
    "c.file_id, c.source_guard, c.profile_hash, c.payload, c.record_sha256, c.last_access_day";

pub(super) fn sql<T>(deadline: Instant, result: rusqlite::Result<T>) -> Result<T, ReportError> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            check_time(deadline)?;
            let code = match error.sqlite_error_code() {
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => "SCAN_CACHE_BUSY",
                _ => "SCAN_CACHE_DATABASE_FAILED",
            };
            Err(ReportError::new(code, error.to_string()))
        }
    }
}

pub(super) fn refresh_timeout(
    connection: &Connection,
    deadline: Instant,
) -> Result<(), ReportError> {
    check_time(deadline)?;
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .min(MAX_BUSY_WAIT);
    sql(deadline, connection.busy_timeout(wait))
}

pub(super) fn open(
    path: &Path,
    flags: OpenFlags,
    deadline: Instant,
) -> Result<Connection, ReportError> {
    check_time(deadline)?;
    let database = sql(
        deadline,
        Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW),
    )?;
    refresh_timeout(&database, deadline)?;
    // A cache read never checkpoints on connection close.
    sql(
        deadline,
        database.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true),
    )?;
    sql(
        deadline,
        database.progress_handler(4_096, Some(move || Instant::now() >= deadline)),
    )?;
    sql(
        deadline,
        database.execute_batch(
            "PRAGMA synchronous=NORMAL;
         PRAGMA temp_store=MEMORY;
         PRAGMA cache_size=-32768;
         PRAGMA mmap_size=134217728;
         PRAGMA trusted_schema=OFF;",
        ),
    )?;
    Ok(database)
}

pub(super) fn check_paths(path: &Path, standalone: bool) -> Result<(), ReportError> {
    reject_redirects(path, REDIRECTED)?;
    // The database and sidecars share the already validated ancestor chain.
    for suffix in ["-wal", "-shm", "-journal"] {
        let info = match fs::symlink_metadata(sidecar(path, suffix)) {
            Ok(info) => info,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if crate::infra::fs::is_redirect(&info) {
            return Err(ReportError::new(REDIRECTED, "路径包含链接或重定向"));
        }
        if standalone || !info.is_file() {
            return Err(invalid("扫描缓存存在未配对的日志或共享内存文件"));
        }
    }
    Ok(())
}

pub(super) fn verify_schema(connection: &Connection) -> Result<(), ReportError> {
    fn pragma(connection: &Connection, name: &str) -> rusqlite::Result<i64> {
        connection.pragma_query_value(None, name, |row| row.get(0))
    }
    let inspect = || -> rusqlite::Result<bool> {
        let mode: String = connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        if pragma(connection, "application_id")? != APPLICATION_ID
            || pragma(connection, "user_version")? != 4
            || pragma(connection, "auto_vacuum")? != 1
            || mode != "wal"
        {
            return Ok(false);
        }
        let mut expected: HashSet<_> = SCHEMA
            .split(';')
            .map(str::trim)
            .filter(|statement| statement.starts_with("CREATE "))
            .collect();
        let mut stmt = connection
            .prepare("SELECT sql FROM main.sqlite_schema WHERE name NOT GLOB 'sqlite_*'")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if !expected.remove(row.get_ref(0)?.as_str()?) {
                return Ok(false);
            }
        }
        Ok(expected.is_empty())
    };
    match inspect() {
        Ok(true) => Ok(()),
        Ok(false) => Err(schema_error()),
        Err(error) => Err(ReportError::new("SCAN_CACHE_SCHEMA", error.to_string())),
    }
}

pub(super) fn open_verified(
    path: &Path,
    flags: OpenFlags,
    deadline: Instant,
) -> Result<Connection, ReportError> {
    let db = open(path, flags, deadline)?;
    let schema = verify_schema(&db);
    check_time(deadline)?;
    schema?;
    Ok(db)
}

fn schema_error() -> ReportError {
    ReportError::new("SCAN_CACHE_SCHEMA", "数据库不符合扫描缓存 v4 的身份或结构")
}

pub(super) fn install_empty(
    path: &Path,
    limit: u64,
    deadline: Instant,
) -> Result<fs::File, ReportError> {
    const WAL_INDEX_PAGE: u64 = 32 * 1024;
    check_time(deadline)?;
    check_paths(path, true)?;
    let installed = write_immutable_file(
        path,
        &[],
        REDIRECTED,
        |parent| {
            let stage = temporary_file(parent)?;
            check_paths(stage.path(), true)?;
            let db = open(stage.path(), OpenFlags::SQLITE_OPEN_READ_WRITE, deadline)?;
            let schema = format!(
                "PRAGMA journal_mode=MEMORY; PRAGMA auto_vacuum=FULL; BEGIN IMMEDIATE; {SCHEMA} COMMIT;"
            );
            sql(deadline, db.execute_batch(&schema))?;
            check_time(deadline)?;
            let size = stage.as_file().metadata()?.len();
            if size.saturating_add(WAL_INDEX_PAGE) > eviction_target(limit) {
                return Err(invalid("扫描缓存容量不足以建立数据库和共享内存"));
            }
            if !check_integrity(&db, deadline)? {
                return Err(invalid("初始扫描缓存完整性检查失败"));
            }
            let mode: String = sql(
                deadline,
                db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)),
            )?;
            if mode != "wal" {
                return Err(schema_error());
            }
            drop(db);
            check_paths(stage.path(), true)?;
            check_paths(path, true)?;
            check_time(deadline)?;
            Ok(stage)
        },
        |_| Err(invalid("扫描缓存安装时目标文件已存在")),
    )?;
    let ImmutableInstall::Created(file) = installed else {
        return Err(invalid("扫描缓存已存在"));
    };
    check_time(deadline)?;
    check_paths(path, true)?;
    let pin = pin_file(path)?;
    if immutable_file_info(&pin)? != (immutable_file_info(&file)?.0, 1) {
        return Err(invalid("扫描缓存安装期间文件已被替换"));
    }
    check_time(deadline)?;
    Ok(pin)
}

fn wal_len(path: &Path) -> Result<u64, ReportError> {
    optional_len(&sidecar(path, "-wal"))
}

fn log_len(path: &Path) -> Result<u64, ReportError> {
    Ok(wal_len(path)?.saturating_add(optional_len(&sidecar(path, "-shm"))?))
}

pub(super) fn disk_len(path: &Path) -> Result<u64, ReportError> {
    Ok(optional_len(path)?.saturating_add(log_len(path)?))
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn optional_len(path: &Path) -> Result<u64, ReportError> {
    match fs::metadata(path) {
        Ok(info) => Ok(info.len()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn checkpoint_if_needed(
    connection: &Connection,
    path: &Path,
    limit: u64,
    deadline: Instant,
) -> Result<(), ReportError> {
    let wal = wal_len(path)?;
    if wal == 0 || disk_len(path)? <= limit {
        return Ok(());
    }
    refresh_timeout(connection, deadline)?;
    let busy: i64 = sql(
        deadline,
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0)),
    )?;
    if busy != 0 {
        check_time(deadline)?;
        return Err(ReportError::new(
            "SCAN_CACHE_BUSY",
            "SQLite 读事务阻止了扫描缓存检查点",
        ));
    }
    Ok(())
}

pub(super) fn row_key(row: &Row<'_>) -> rusqlite::Result<CacheKey> {
    Ok(CacheKey {
        file_id: row.get(0)?,
        source_guard: row.get(1)?,
        profile_hash: row.get(2)?,
    })
}

fn key_params<'a>(keys: &'a [&CacheKey]) -> impl Iterator<Item = &'a str> {
    keys.iter().flat_map(|key| {
        [
            key.file_id.as_str(),
            key.source_guard.as_str(),
            key.profile_hash.as_str(),
        ]
    })
}

fn placeholders(count: usize) -> String {
    std::iter::repeat_n("(?,?,?)", count)
        .collect::<Vec<_>>()
        .join(",")
}

pub(super) fn read_batch(
    connection: &Connection,
    deadline: Instant,
    keys: &[&CacheKey],
    mut read: impl FnMut(&Row<'_>) -> rusqlite::Result<()>,
) -> Result<(), ReportError> {
    if keys.is_empty() {
        return Ok(());
    }
    let query = format!(
        "WITH wanted(file_id, source_guard, profile_hash) AS (VALUES {})
         SELECT {LOOKUP_COLUMNS}, c.parser_backend, c.content_sha256, c.source_sha256, c.content_text, 1
         FROM wanted CROSS JOIN parse_cache AS c USING (file_id, source_guard, profile_hash)
         WHERE length(c.payload) <= {MAX_RECORD_BYTES} AND octet_length(c.content_text) <= {MAX_CONTENT_BYTES}
         UNION ALL
         SELECT {LOOKUP_COLUMNS}, NULL, NULL, NULL, NULL, 0
         FROM wanted CROSS JOIN pdf_negative_cache AS c USING (file_id, source_guard, profile_hash)
         WHERE length(c.payload) <= {MAX_RECORD_BYTES}",
        placeholders(keys.len()),
    );
    refresh_timeout(connection, deadline)?;
    let mut statement = sql(deadline, connection.prepare_cached(&query))?;
    let mut rows = sql(
        deadline,
        statement.query(params_from_iter(key_params(keys))),
    )?;
    while let Some(row) = sql(deadline, rows.next())? {
        check_time(deadline)?;
        sql(deadline, read(row))?;
    }
    Ok(())
}

pub(super) fn write_entries(
    tx: &Transaction<'_>,
    deadline: Instant,
    hits: &CacheHits,
    entries: Vec<EncodedEntry>,
    day: i64,
    now_ms: i64,
) -> Result<(), ReportError> {
    for entry in entries {
        check_time(deadline)?;
        let key = &entry.key;
        refresh_timeout(tx, deadline)?;
        let remove_opposite = if entry.parse.is_some() {
            "DELETE FROM pdf_negative_cache WHERE file_id=?1 AND source_guard=?2 AND profile_hash=?3"
        } else {
            "DELETE FROM parse_cache WHERE file_id=?1 AND source_guard=?2 AND profile_hash=?3"
        };
        let mut opposite = sql(deadline, tx.prepare_cached(remove_opposite))?;
        sql(
            deadline,
            opposite.execute(params![key.file_id, key.source_guard, key.profile_hash]),
        )?;
        if let Some(parse) = entry.parse {
            let mut insert = sql(deadline, tx.prepare_cached(
                "INSERT INTO parse_cache
                   (file_id,source_guard,profile_hash,parser_backend,content_text,content_sha256,source_sha256,payload,record_sha256,last_access_day,written_at_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
                 ON CONFLICT(file_id,source_guard,profile_hash) DO UPDATE SET
                   parser_backend=excluded.parser_backend, content_text=excluded.content_text,
                   content_sha256=excluded.content_sha256,
                   source_sha256=excluded.source_sha256, payload=excluded.payload, record_sha256=excluded.record_sha256,
                   last_access_day=max(last_access_day,excluded.last_access_day), written_at_ms=excluded.written_at_ms",
            ))?;
            sql(
                deadline,
                insert.execute(params![
                    key.file_id,
                    key.source_guard,
                    key.profile_hash,
                    parse.backend,
                    parse.content_text,
                    parse.content_sha256,
                    parse.source_sha256,
                    entry.payload,
                    entry.record_sha256,
                    day,
                    now_ms
                ]),
            )?;
        } else {
            let mut insert = sql(deadline, tx.prepare_cached(
                "INSERT INTO pdf_negative_cache
                   (file_id,source_guard,profile_hash,payload,record_sha256,last_access_day,written_at_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(file_id,source_guard,profile_hash) DO UPDATE SET
                   payload=excluded.payload, record_sha256=excluded.record_sha256,
                   last_access_day=max(last_access_day,excluded.last_access_day), written_at_ms=excluded.written_at_ms",
            ))?;
            sql(
                deadline,
                insert.execute(params![
                    key.file_id,
                    key.source_guard,
                    key.profile_hash,
                    entry.payload,
                    entry.record_sha256,
                    day,
                    now_ms
                ]),
            )?;
        }
    }
    for (table, parse) in [("parse_cache", true), ("pdf_negative_cache", false)] {
        let keys: Vec<_> = hits
            .entries
            .iter()
            .filter_map(|(key, hit)| {
                (hit.last_access_day < day && hit.parsed == parse).then_some(key)
            })
            .collect();
        for chunk in keys.chunks(256) {
            refresh_timeout(tx, deadline)?;
            let query = format!(
                "UPDATE {table} SET last_access_day=?1 WHERE last_access_day<?1
                   AND (file_id,source_guard,profile_hash) IN (VALUES {})",
                placeholders(chunk.len())
            );
            let mut statement = sql(deadline, tx.prepare_cached(&query))?;
            sql(deadline, statement.raw_bind_parameter(1, day))?;
            for (index, key) in key_params(chunk).enumerate() {
                sql(deadline, statement.raw_bind_parameter(index + 2, key))?;
            }
            sql(deadline, statement.raw_execute())?;
        }
    }
    Ok(())
}

pub(super) fn write_snapshot(
    tx: &Transaction<'_>,
    deadline: Instant,
    snapshot: EncodedSnapshot,
    day: i64,
    now_ms: i64,
) -> Result<(), ReportError> {
    refresh_timeout(tx, deadline)?;
    sql(deadline, tx.execute(
        "INSERT INTO scan_snapshots(snapshot_key,manifest,refs,record_sha256,last_access_day,written_at_ms)
         VALUES (?1,?2,?3,?4,?5,?6)
         ON CONFLICT(snapshot_key) DO UPDATE SET manifest=excluded.manifest,refs=excluded.refs,
            record_sha256=excluded.record_sha256,last_access_day=max(last_access_day,excluded.last_access_day),
            written_at_ms=excluded.written_at_ms",
        params![snapshot.key, snapshot.manifest, snapshot.refs, snapshot.fingerprint, day, now_ms],
    ))?;
    Ok(())
}

pub(super) fn prune_snapshots(tx: &Transaction<'_>, deadline: Instant) -> Result<(), ReportError> {
    refresh_timeout(tx, deadline)?;
    sql(
        deadline,
        tx.execute(
            "DELETE FROM scan_snapshots AS s WHERE CASE
            WHEN NOT json_valid(s.refs) OR json_type(s.refs) <> 'array' THEN 1
            ELSE EXISTS (
                SELECT 1 FROM json_each(s.refs) AS r WHERE CASE
                    WHEN r.type <> 'object' THEN 1
                    WHEN r.value ->> '$.reference.kind' = 'parse' THEN NOT EXISTS (
                        SELECT 1 FROM parse_cache AS c
                        WHERE c.file_id = r.value ->> '$.reference.key.file_id'
                          AND c.source_guard = r.value ->> '$.reference.key.source_guard'
                          AND c.profile_hash = r.value ->> '$.reference.key.profile_hash'
                          AND c.record_sha256 = r.value ->> '$.record_sha256')
                    WHEN r.value ->> '$.reference.kind' = 'negative' THEN NOT EXISTS (
                        SELECT 1 FROM pdf_negative_cache AS c
                        WHERE c.file_id = r.value ->> '$.reference.key.file_id'
                          AND c.source_guard = r.value ->> '$.reference.key.source_guard'
                          AND c.profile_hash = r.value ->> '$.reference.key.profile_hash'
                          AND c.record_sha256 = r.value ->> '$.record_sha256')
                    ELSE 1 END)
            END",
            [],
        ),
    )?;
    Ok(())
}

fn eviction_target(max_bytes: u64) -> u64 {
    // SQLite may still append dirty cache pages at COMMIT after this check.
    max_bytes - (max_bytes / 16).min(32 * 1024 * 1024)
}

pub(super) fn evict(
    tx: &Transaction<'_>,
    path: &Path,
    max_bytes: u64,
    deadline: Instant,
) -> Result<(), ReportError> {
    let page_size: i64 = sql(
        deadline,
        tx.pragma_query_value(None, "page_size", |row| row.get(0)),
    )?;
    let target = eviction_target(max_bytes);
    let mut removed_reference = false;
    loop {
        refresh_timeout(tx, deadline)?;
        let pages: i64 = sql(
            deadline,
            tx.pragma_query_value(None, "page_count", |row| row.get(0)),
        )?;
        let free: i64 = sql(
            deadline,
            tx.pragma_query_value(None, "freelist_count", |row| row.get(0)),
        )?;
        if (pages.saturating_sub(free).saturating_mul(page_size).max(0) as u64)
            .saturating_add(log_len(path)?)
            <= target
        {
            break;
        }
        let victim: Option<(u8, String, String, String)> = sql(
            deadline,
            tx.query_row(
                "WITH
             p AS (SELECT file_id,source_guard,profile_hash,last_access_day,written_at_ms
                 FROM parse_cache ORDER BY last_access_day,written_at_ms,file_id,source_guard,profile_hash LIMIT 1),
             n AS (SELECT file_id,source_guard,profile_hash,last_access_day,written_at_ms
                 FROM pdf_negative_cache ORDER BY last_access_day,written_at_ms,file_id,source_guard,profile_hash LIMIT 1),
             s AS (SELECT snapshot_key,last_access_day,written_at_ms
                 FROM scan_snapshots ORDER BY last_access_day,written_at_ms,snapshot_key LIMIT 1)
             SELECT 0,* FROM p UNION ALL SELECT 1,* FROM n
                 UNION ALL SELECT 2,snapshot_key,'','',last_access_day,written_at_ms FROM s
             ORDER BY 5,6,1,2,3,4 LIMIT 1",
                [],
                |row| row.try_into(),
            )
            .optional(),
        )?;
        let Some((table, a, b, c)) = victim else {
            return Err(invalid("扫描缓存无法在大小上限内提交"));
        };
        if table == 2 {
            sql(
                deadline,
                tx.execute("DELETE FROM scan_snapshots WHERE snapshot_key=?1", [a]),
            )?;
        } else {
            let table = if table == 0 {
                "parse_cache"
            } else {
                "pdf_negative_cache"
            };
            let query = format!(
                "DELETE FROM {table} WHERE file_id=?1 AND source_guard=?2 AND profile_hash=?3"
            );
            sql(
                deadline,
                sql(deadline, tx.prepare_cached(&query))?.execute(params![a, b, c]),
            )?;
            removed_reference = true;
        }
    }
    if removed_reference {
        prune_snapshots(tx, deadline)?;
    }
    Ok(())
}

pub(super) fn read_snapshot(
    connection: &Connection,
    deadline: Instant,
    snapshot_key: &str,
) -> Result<Option<StoredSnapshot>, ReportError> {
    refresh_timeout(connection, deadline)?;
    let row: Option<(Vec<u8>, String, String, i64)> = sql(
        deadline,
        connection
            .query_row(
                "SELECT manifest, refs, record_sha256, last_access_day FROM scan_snapshots
                     WHERE snapshot_key=?1 AND length(manifest) + octet_length(refs) <= ?2",
                params![snapshot_key, MAX_SNAPSHOT_BYTES as i64],
                |row| row.try_into(),
            )
            .optional(),
    )?;
    let Some((manifest, refs, record_sha256, access_day)) = row else {
        return Ok(None);
    };
    let Some((origin, _)) = manifest.split_first_chunk::<8>() else {
        return Ok(None);
    };
    let origin = u64::from_le_bytes(*origin);
    if origin == 0 || snapshot_hash(snapshot_key, &manifest, &refs) != record_sha256 {
        return Ok(None);
    }
    let Ok(references) = serde_json::from_str::<Vec<BoundReference>>(&refs) else {
        return Ok(None);
    };
    Ok(Some(StoredSnapshot {
        origin,
        manifest,
        references,
        access_day,
    }))
}

pub(super) fn touch_snapshots(
    tx: &Transaction,
    access_days: &HashMap<String, i64>,
    day: i64,
    deadline: Instant,
) -> Result<(), ReportError> {
    for (key, access) in access_days {
        if *access < day {
            refresh_timeout(tx, deadline)?;
            sql(deadline, tx.execute(
                    "UPDATE scan_snapshots SET last_access_day=?1 WHERE snapshot_key=?2 AND last_access_day<?1",
                    params![day, key],
                ))?;
        }
    }
    Ok(())
}

pub(super) fn check_integrity(
    connection: &Connection,
    deadline: Instant,
) -> Result<bool, ReportError> {
    refresh_timeout(connection, deadline)?;
    let status = sql(
        deadline,
        connection.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0)),
    )?;
    check_time(deadline)?;
    Ok(status == "ok")
}
