mod attachment;
mod extract;
mod query;
mod render;
mod report_json;
mod revision;
mod storage;
mod terms;
mod types;

pub use render::render;
pub use types::{SearchOptions, SearchRequest};

use self::types::{index_error, source_error, INDEX_VERSION, SEARCH_DB_ERROR, SEARCH_INDEX_ERROR};
use crate::{
    config::AppConfig,
    infra::{
        json::digest,
        sqlite::{
            check_db_path, commit_or_defer_busy, open_read_only_nolock, open_read_write_index,
        },
    },
    store::REPORT_TABLES,
    ReportError,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, time::Duration};

fn open_writer(path: &Path, reports: &Path) -> Result<Connection, ReportError> {
    let index = open_read_write_index(path, SEARCH_INDEX_ERROR, index_error)?;
    let identity = |file| {
        daily_parsers::discovery::file_identity_sha256(&file)
            .ok_or_else(|| index_error("无法核对数据库文件身份"))
    };
    let source = identity(std::fs::File::open(reports).map_err(source_error)?)?;
    if identity(std::fs::File::open(path).map_err(index_error)?)? == source {
        return Err(index_error("检索索引与报告库指向同一文件"));
    }
    index
        .busy_timeout(Duration::from_secs(30))
        .map_err(index_error)?;
    index
        .execute_batch("PRAGMA mmap_size=134217728; PRAGMA synchronous=NORMAL")
        .map_err(index_error)?;
    storage::enable_compaction(&index)?;
    Ok(index)
}

fn cached_revision(index: &Connection) -> rusqlite::Result<Option<(String, Option<String>)>> {
    if !storage::has_metadata(index)? {
        return Ok(None);
    }
    index
        .query_row(
            "SELECT r.value,(SELECT value FROM index_meta WHERE key='checked_revision')
             FROM index_meta r, index_meta s
             WHERE r.key='source_revision' AND s.key='schema_version' AND s.value=?",
            [INDEX_VERSION],
            |row| row.try_into(),
        )
        .optional()
}

fn index_metadata(index: &Connection) -> rusqlite::Result<BTreeMap<String, String>> {
    let mut stmt = index.prepare("SELECT key, value FROM index_meta")?;
    let rows = stmt.query_map([], |row| row.try_into())?;
    rows.collect()
}

pub fn execute(
    config: &AppConfig,
    request: &(impl SearchRequest + ?Sized),
) -> Result<Value, ReportError> {
    let args = request.options();
    let input = args.query.unwrap_or("");
    let query = if args.phrase { input } else { input.trim() };
    if !args.reindex && query.trim().is_empty() {
        return Err(ReportError::new(
            "SEARCH_QUERY_EMPTY",
            "请输入非空检索关键词",
        ));
    }
    let report_path = config.reports_db_path();
    check_db_path(&report_path, SEARCH_DB_ERROR)?;
    if !report_path.exists() {
        return Err(ReportError::new(
            "SEARCH_DB_MISSING",
            "报告库不存在，请先生成报告或检查配置中的数据库目录",
        ));
    }
    let index_path = config.search_db_path();
    if !args.reindex && index_path.try_exists().map_err(index_error)? {
        check_db_path(&index_path, SEARCH_INDEX_ERROR)?;
        let mut index = open_read_only_nolock(&index_path).map_err(index_error)?;
        index
            .execute_batch("PRAGMA busy_timeout=30000; PRAGMA mmap_size=134217728")
            .map_err(index_error)?;
        let reader = index.transaction().map_err(index_error)?;
        let cached = match cached_revision(&reader) {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.extended_code == rusqlite::ffi::SQLITE_READONLY_ROLLBACK =>
            {
                None
            }
            other => other.map_err(index_error)?,
        };
        if let Some((cached, checked)) = cached {
            let trusted = checked.as_ref() == Some(&cached)
                && storage::guarded(&reader).map_err(index_error)?;
            let mut reports = open_read_only_nolock(&report_path).map_err(source_error)?;
            let snapshot = reports.transaction().map_err(source_error)?;
            if (trusted
                || index_path
                    .metadata()
                    .map_err(index_error)?
                    .permissions()
                    .readonly())
                && revision::matches(
                    &snapshot,
                    revision::source_revision(&snapshot).as_deref(),
                    Some(&cached),
                    checked.as_deref(),
                )
                && storage::intact(&reader, false).map_err(index_error)?
            {
                drop(snapshot);
                return query::search(&reader, &args, query, false, 0, !trusted)
                    .map_err(index_error);
            }
        }
    }
    let mut index = open_writer(&index_path, &report_path)?;
    let transaction = index
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(index_error)?;
    storage::prepare_metadata(&transaction)?;
    let metadata = index_metadata(&transaction).map_err(index_error)?;
    let guarded = storage::guarded(&transaction).map_err(index_error)?;
    let stored = metadata.get("source_revision");
    let checked = metadata.get("checked_revision");
    let force = args.reindex
        || metadata.get("schema_version").map(String::as_str) != Some(INDEX_VERSION)
        || !storage::intact(&transaction, !guarded || stored != checked).map_err(index_error)?;
    if force || !guarded {
        storage::remove_guards(&transaction).map_err(index_error)?;
    }
    // Serialize index writers before opening the source. All source reads, including the
    // revision, then see the same committed snapshot (also in WAL mode).
    check_db_path(&report_path, SEARCH_DB_ERROR)?;
    let mut reports = open_read_only_nolock(&report_path).map_err(source_error)?;
    let snapshot = reports.transaction().map_err(source_error)?;
    let mut revision = revision::source_revision(&snapshot);
    let current = !force
        && revision::matches(
            &snapshot,
            revision.as_deref(),
            stored.map(String::as_str),
            checked.map(String::as_str),
        );
    let summary = if current {
        revision = stored.cloned();
        json!({"index_rebuilt": false, "source_rows_read": 0})
    } else {
        refresh(&snapshot, &transaction, &metadata, force, revision.as_mut())?
    };
    drop(snapshot);
    if force || !guarded {
        storage::guard_changes(&transaction).map_err(index_error)?;
    }
    for key in ["source_revision", "checked_revision"] {
        if metadata.get(key) != revision.as_ref() {
            match &revision {
                Some(value) => transaction.execute(
                    "INSERT OR REPLACE INTO index_meta(key,value) VALUES (?,?)",
                    [key, value],
                ),
                None => transaction.execute("DELETE FROM index_meta WHERE key=?", [key]),
            }
            .map_err(index_error)?;
        }
    }
    let result = if args.reindex {
        summary
    } else {
        query::search(
            &transaction,
            &args,
            query,
            summary["index_rebuilt"] == true,
            summary["source_rows_read"].as_u64().unwrap_or_default(),
            false,
        )
        .map_err(index_error)?
    };
    if current {
        // A legacy index may have other readers. Only the verification metadata is new.
        transaction
            .busy_timeout(Duration::ZERO)
            .map_err(index_error)?;
        commit_or_defer_busy(transaction).map_err(index_error)?;
    } else {
        transaction.commit().map_err(index_error)?;
    }
    Ok(result)
}

fn refresh(
    reports: &Transaction<'_>,
    index: &Connection,
    metadata: &BTreeMap<String, String>,
    force: bool,
    mut revision: Option<&mut String>,
) -> Result<Value, ReportError> {
    let mut tables = Vec::new();
    let mut signature = Vec::new();
    let mut count = 0;
    let mut latest: Option<String> = None;
    for table in REPORT_TABLES {
        if let Some((rows, updated_at)) = table.search_stats(reports).map_err(source_error)? {
            count += rows;
            latest = latest.max(updated_at.clone());
            signature.push((table.name, rows, updated_at));
            tables.push(table);
        }
    }
    if force {
        storage::initialize(index)?;
    }
    let mut previous: BTreeMap<(String, String), String> = if force {
        BTreeMap::new()
    } else {
        index
            .prepare("SELECT kind, report_key, raw_sha256 FROM indexed_reports")
            .map_err(index_error)?
            .query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))
            .map_err(index_error)?
            .collect::<Result<_, _>>()
            .map_err(index_error)?
    };
    let mut changed = force;
    let mut source_rows_read = 0_u64;
    // SQLite stores BLOB slices in the database encoding. Rust offsets are UTF-8.
    let utf8 = index
        .pragma_query_value(None, "encoding", |row| {
            Ok(row.get_ref(0)?.as_str()? == "UTF-8")
        })
        .map_err(index_error)?;
    let mut update = index.prepare(
        "INSERT INTO indexed_reports(kind,report_key,raw_sha256,fragments) VALUES (?1,?2,?3,?4)
         ON CONFLICT(kind,report_key) DO UPDATE SET raw_sha256=excluded.raw_sha256,fragments=excluded.fragments"
    ).map_err(index_error)?;
    for table in tables {
        let mut select = table.select_report_json(reports).map_err(source_error)?;
        let mut rows = select.query([]).map_err(source_error)?;
        while let Some(row) = rows.next().map_err(source_error)? {
            let key: String = row.get(0).map_err(source_error)?;
            let raw = row
                .get_ref(1)
                .map_err(source_error)?
                .as_str_or_null()
                .map_err(source_error)?
                .unwrap_or("");
            source_rows_read += 1;
            let mut hash = digest(raw.as_bytes());
            if table.kind == "daily" && raw.len() >= report_json::LARGE_DAILY_BYTES {
                hash.push_str(report_json::DAILY_PROJECTION);
                if let Some(revision) = revision.take() {
                    revision.push_str(report_json::DAILY_PROJECTION);
                }
            }
            let old = if previous.is_empty() {
                None
            } else {
                previous.remove(&(table.kind.to_owned(), key.clone()))
            };
            if old.as_ref() == Some(&hash) {
                continue;
            }
            changed = true;
            if old.is_some() {
                storage::delete_report(index, table.kind, &key).map_err(index_error)?;
            }
            let fragments = extract::fragments(raw, table.kind, &key);
            update
                .execute(params![table.kind, key, hash, fragments.len() as i64])
                .map_err(index_error)?;
            if !fragments.is_empty() {
                storage::insert_report(index, table.kind, &key, fragments, utf8)
                    .map_err(index_error)?;
            }
        }
    }
    for (kind, key) in previous.into_keys() {
        changed = true;
        storage::delete_report(index, &kind, &key).map_err(index_error)?;
        index
            .execute(
                "DELETE FROM indexed_reports WHERE kind=?1 AND report_key=?2",
                params![kind, key],
            )
            .map_err(index_error)?;
    }
    if force {
        storage::optimize(index).map_err(index_error)?;
    }
    let (indexed_fragments, skipped_reports): (i64, i64) = index.query_one(
        "SELECT coalesce(sum(fragments),0),count(*) FILTER (WHERE fragments=0) FROM indexed_reports",
        [],
        |row| row.try_into(),
    ).map_err(index_error)?;
    let current = [
        ("schema_version", INDEX_VERSION.to_owned()),
        ("source_count", count.to_string()),
        ("source_max_updated_at", latest.unwrap_or_default()),
        ("source_tables", json!(signature).to_string()),
        ("indexed_fragments", indexed_fragments.to_string()),
        ("skipped_reports", skipped_reports.to_string()),
    ];
    changed |= current.iter().any(|(k, v)| metadata.get(*k) != Some(v));
    if changed {
        let mut set = index.prepare(
            "INSERT INTO index_meta(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value"
        ).map_err(index_error)?;
        for (key, value) in current {
            set.execute(params![key, value]).map_err(index_error)?;
        }
    }
    Ok(json!({
        "index_rebuilt": changed,
        "source_rows_read": source_rows_read,
        "source_count": count,
        "indexed_fragments": indexed_fragments,
        "skipped_reports": skipped_reports,
    }))
}
