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
        sqlite::{
            check_db_path, commit_or_defer_busy, open_read_only_nolock, open_temporary_index,
        },
    },
    store::REPORT_TABLES,
    ReportError,
};
use rusqlite::{Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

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
        if let Some(result) = query_cached(&index_path, &report_path, args, query)? {
            return Ok(result);
        }
    }
    let mut index = storage::open_writer(&index_path, &report_path)?;
    let transaction = index
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(index_error)?;
    update_and_query(transaction, &report_path, args, query, false)
}

// 旧 v7 可以在读事务中验证。缺少修订或结构不完整时才返回调用方按常规刷新。
fn query_cached(
    index_path: &Path,
    report_path: &Path,
    args: SearchOptions<'_>,
    query: &str,
) -> Result<Option<Value>, ReportError> {
    check_db_path(index_path, SEARCH_INDEX_ERROR)?;
    let mut index = open_read_only_nolock(index_path).map_err(index_error)?;
    index
        .execute_batch("PRAGMA busy_timeout=30000; PRAGMA mmap_size=134217728")
        .map_err(index_error)?;
    let reader = index.transaction().map_err(index_error)?;
    let cached = match storage::cached_revision(&reader) {
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code == rusqlite::ffi::SQLITE_READONLY_ROLLBACK =>
        {
            return Ok(None);
        }
        other => other.map_err(index_error)?,
    };
    let Some((cached, checked)) = cached else {
        return Ok(None);
    };
    let trusted =
        checked.as_ref() == Some(&cached) && storage::guarded(&reader).map_err(index_error)?;
    let read_only = || {
        index_path
            .metadata()
            .map(|meta| meta.permissions().readonly())
            .map_err(index_error)
    };
    if !trusted && !read_only()? {
        return Ok(None);
    }
    let mut reports = open_read_only_nolock(report_path).map_err(source_error)?;
    let snapshot = reports.transaction().map_err(source_error)?;
    if !revision::matches(
        &snapshot,
        revision::source_revision(&snapshot).as_deref(),
        Some(&cached),
        checked.as_deref(),
    ) || !storage::intact(&reader, false).map_err(index_error)?
    {
        return Ok(None);
    }
    drop(snapshot);
    let verified = storage::ranges_verified(&reader, trusted.then_some(cached.as_str()))
        .map_err(index_error)?;
    if !verified && trusted && !read_only()? {
        let mut writer = storage::open_index(index_path, report_path)?;
        if let Some(tx) = storage::try_upgrade(&mut writer).map_err(index_error)? {
            drop(reader);
            return update_and_query(tx, report_path, args, query, true).map(Some);
        };
    }
    if verified || storage::valid_locations(&reader).map_err(index_error)? {
        return query::search(&reader, &args, query, false, 0, !trusted)
            .map(Some)
            .map_err(index_error);
    }
    // 已确认的坏索引不能再参与排序。只读或写锁繁忙时在私有临时库中重建。
    drop(reader);
    let mut temporary = open_temporary_index().map_err(index_error)?;
    let transaction = temporary.transaction().map_err(index_error)?;
    update_and_query(transaction, report_path, args, query, false).map(Some)
}

fn update_and_query(
    transaction: Transaction<'_>,
    report_path: &Path,
    args: SearchOptions<'_>,
    query: &str,
    optional_upgrade: bool,
) -> Result<Value, ReportError> {
    let update = storage::IndexUpdate::begin(&transaction, args.reindex)?;
    let (stored, checked) = update.revisions();
    // Serialize index writers before opening the source. All source reads, including the
    // revision, then see the same committed snapshot (also in WAL mode).
    check_db_path(report_path, SEARCH_DB_ERROR)?;
    let mut reports = open_read_only_nolock(report_path).map_err(source_error)?;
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
    if current || optional_upgrade {
        // 旧索引升级时可能有并行读者。只在确认回滚后交付本次查询，显式重建仍须提交。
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
    let mut registry = update.reports()?;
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
            let mut hash = digest(raw.as_bytes());
            if table.kind == "daily" && raw.len() >= report_json::LARGE_DAILY_BYTES {
                hash.push_str(report_json::DAILY_PROJECTION);
                if let Some(revision) = revision.take() {
                    revision.push_str(report_json::DAILY_PROJECTION);
                }
            }
            registry
                .sync(table.kind, &key, &hash, || {
                    extract::fragments(raw, table.kind, &key)
                })
                .map_err(index_error)?;
        }
    }
    registry.finish(count, latest, json!(signature).to_string())
}
