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
        sqlite::{check_db_path, open_read_only_nolock, open_read_write_index},
    },
    store::{ReportTable, REPORT_TABLES},
    ReportError,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, time::Duration};

struct SourceState {
    tables: Vec<&'static ReportTable>,
    metadata: BTreeMap<String, String>,
    count: i64,
}

fn open_reports(path: &Path) -> Result<Connection, ReportError> {
    check_db_path(path, SEARCH_DB_ERROR)?;
    open_read_only_nolock(path).map_err(source_error)
}

fn cached_revision(index: &Connection) -> rusqlite::Result<Option<String>> {
    let revision = index
        .query_row(
            "SELECT r.value FROM index_meta r, index_meta s
         WHERE r.key='source_revision' AND s.key='schema_version' AND s.value=?",
            [INDEX_VERSION],
            |row| row.get(0),
        )
        .optional();
    if revision.is_err() {
        let initialized: bool = index.query_one(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='index_meta' AND type='table')",
            [],
            |row| row.get(0),
        )?;
        if !initialized {
            return Ok(None);
        }
    }
    revision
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
    let mut index =
        open_read_write_index(&config.search_db_path(), SEARCH_INDEX_ERROR, index_error)?;
    index
        .busy_timeout(Duration::from_secs(30))
        .map_err(index_error)?;
    index
        .execute_batch("PRAGMA mmap_size=134217728")
        .map_err(index_error)?;
    if !args.reindex {
        let reader = index.transaction().map_err(index_error)?;
        if let Some(cached) = cached_revision(&reader).map_err(index_error)? {
            let mut reports = open_reports(&report_path)?;
            let snapshot = reports.transaction().map_err(source_error)?;
            if revision::matches(&snapshot, &cached) {
                drop(snapshot);
                return query::search(&reader, &args, query, false, 0);
            }
        }
    }
    index
        .execute_batch("PRAGMA synchronous=NORMAL")
        .map_err(index_error)?;
    storage::enable_compaction(&index).map_err(index_error)?;
    let transaction = index
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(index_error)?;
    transaction
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS index_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)",
        )
        .map_err(index_error)?;
    let metadata: BTreeMap<String, String> = transaction
        .prepare("SELECT key, value FROM index_meta")
        .map_err(index_error)?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(index_error)?
        .collect::<Result<_, _>>()
        .map_err(index_error)?;
    let upgrade = metadata.get("schema_version").map(String::as_str) != Some(INDEX_VERSION);
    if upgrade {
        storage::initialize(&transaction)?;
    }
    // Serialize index writers before opening the source. All source reads, including the
    // revision, then see the same committed snapshot (also in WAL mode).
    let mut reports = open_reports(&report_path)?;
    let snapshot = reports.transaction().map_err(source_error)?;
    let revision = revision::read(&snapshot);
    let force = args.reindex || upgrade;
    let summary = if !force
        && revision
            .as_ref()
            .is_some_and(|v| metadata.get("source_revision") == Some(v))
    {
        json!({"index_rebuilt": false, "source_rows_read": 0})
    } else {
        let state = source_state(&snapshot)?;
        let metadata_changed = state
            .metadata
            .iter()
            .any(|(k, v)| metadata.get(k) != Some(v));
        let summary = refresh(&snapshot, &transaction, &state, force, metadata_changed)?;
        if revision.as_ref() != metadata.get("source_revision") {
            transaction
                .execute("DELETE FROM index_meta WHERE key='source_revision'", [])
                .map_err(index_error)?;
            if let Some(revision) = revision {
                transaction
                    .execute(
                        "INSERT INTO index_meta(key,value) VALUES ('source_revision',?)",
                        [revision],
                    )
                    .map_err(index_error)?;
            }
        }
        summary
    };
    drop(snapshot);
    let result = if args.reindex {
        summary
    } else {
        query::search(
            &transaction,
            &args,
            query,
            summary["index_rebuilt"] == true,
            summary["source_rows_read"].as_u64().unwrap_or_default(),
        )?
    };
    transaction.commit().map_err(index_error)?;
    Ok(result)
}

fn source_state(reports: &Transaction<'_>) -> Result<SourceState, ReportError> {
    let mut tables = Vec::new();
    let mut signature = Vec::new();
    let mut count = 0;
    let mut latest: Option<String> = None;
    for table in REPORT_TABLES {
        let Some((rows, updated_at)) = table.search_stats(reports).map_err(source_error)? else {
            continue;
        };
        count += rows;
        latest = latest.max(updated_at.clone());
        signature.push((table.name, rows, updated_at));
        tables.push(table);
    }
    Ok(SourceState {
        tables,
        count,
        metadata: BTreeMap::from([
            ("schema_version".into(), INDEX_VERSION.into()),
            ("source_count".into(), count.to_string()),
            ("source_max_updated_at".into(), latest.unwrap_or_default()),
            ("source_tables".into(), json!(signature).to_string()),
        ]),
    })
}

fn refresh(
    reports: &Transaction<'_>,
    index: &Connection,
    state: &SourceState,
    force: bool,
    metadata_changed: bool,
) -> Result<Value, ReportError> {
    if force {
        storage::clear(index).map_err(index_error)?;
    }
    let mut previous: BTreeMap<(String, String), String> = index
        .prepare("SELECT kind, report_key, raw_sha256 FROM indexed_reports")
        .map_err(index_error)?
        .query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))
        .map_err(index_error)?
        .collect::<Result<_, _>>()
        .map_err(index_error)?;
    let mut changed = force || metadata_changed;
    let mut source_rows_read = 0_u64;
    // SQLite stores BLOB slices in the database encoding. Rust offsets are UTF-8.
    let utf8 = index
        .pragma_query_value(None, "encoding", |row| {
            Ok(row.get_ref(0)?.as_str()? == "UTF-8")
        })
        .map_err(index_error)?;
    for table in &state.tables {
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
            let sha = digest(raw.as_bytes());
            let old = previous.remove(&(table.kind.to_owned(), key.clone()));
            if old.as_ref() == Some(&sha) {
                continue;
            }
            changed = true;
            if old.is_some() {
                storage::delete_report(index, table.kind, &key).map_err(index_error)?;
            }
            let fragments = extract::fragments(raw, table.kind, &key);
            index.execute(
                "INSERT INTO indexed_reports(kind,report_key,raw_sha256,fragments) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(kind,report_key) DO UPDATE SET raw_sha256=excluded.raw_sha256,fragments=excluded.fragments",
                params![table.kind,key,sha,fragments.len() as i64],
            ).map_err(index_error)?;
            for fragment in fragments {
                storage::insert(index, table.kind, &key, fragment, utf8).map_err(index_error)?;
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
    let (indexed_fragments,skipped_reports):(i64,i64) = index.query_row(
        "SELECT coalesce(sum(fragments),0),count(*) FILTER (WHERE fragments=0) FROM indexed_reports",
        [], |r| Ok((r.get(0)?,r.get(1)?)),
    ).map_err(index_error)?;
    if changed {
        let mut metadata = state.metadata.clone();
        metadata.insert("indexed_fragments".into(), indexed_fragments.to_string());
        metadata.insert("skipped_reports".into(), skipped_reports.to_string());
        for (key, value) in metadata {
            index.execute(
                "INSERT INTO index_meta(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, value],
            ).map_err(index_error)?;
        }
    }
    Ok(json!({
        "index_rebuilt": changed,
        "source_rows_read": source_rows_read,
        "source_count": state.count,
        "indexed_fragments": indexed_fragments,
        "skipped_reports": skipped_reports,
    }))
}
