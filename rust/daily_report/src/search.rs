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

use self::types::{index_error, source_error, IndexSummary, SEARCH_DB_ERROR, SEARCH_INDEX_ERROR};
use crate::{
    config::AppConfig,
    infra::{
        json::digest,
        sqlite::{check_db_path, commit_or_defer_busy, open_read_only_nolock},
    },
    store::REPORT_TABLES,
    ReportError,
};
use rusqlite::{params, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Duration};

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
        let cached = match storage::cached_revision(&reader) {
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
    let mut index = storage::open_writer(&index_path, &report_path)?;
    let transaction = index
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(index_error)?;
    let update = storage::IndexUpdate::begin(&transaction, args.reindex)?;
    let (stored, checked) = update.revisions();
    // Serialize index writers before opening the source. All source reads, including the
    // revision, then see the same committed snapshot (also in WAL mode).
    check_db_path(&report_path, SEARCH_DB_ERROR)?;
    let mut reports = open_read_only_nolock(&report_path).map_err(source_error)?;
    let snapshot = reports.transaction().map_err(source_error)?;
    let mut revision = revision::source_revision(&snapshot);
    let current =
        !update.force && revision::matches(&snapshot, revision.as_deref(), stored, checked);
    let summary = if current {
        revision = stored.map(str::to_owned);
        IndexSummary::default()
    } else {
        refresh(&snapshot, &update, revision.as_mut())?
    };
    drop(snapshot);
    update.finish(revision.as_deref())?;
    let result = if args.reindex {
        json!(summary)
    } else {
        query::search(
            &transaction,
            &args,
            query,
            summary.index_rebuilt,
            summary.source_rows_read,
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
    update: &storage::IndexUpdate<'_>,
    mut revision: Option<&mut String>,
) -> Result<IndexSummary, ReportError> {
    let index = update.index;
    let force = update.force;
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
    let mut upsert = index.prepare(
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
            upsert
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
    update.record_summary(
        IndexSummary {
            index_rebuilt: changed,
            source_rows_read,
            source_count: count,
            indexed_fragments,
            skipped_reports,
        },
        latest,
        json!(signature).to_string(),
    )
}
