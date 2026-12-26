pub(crate) const PERSONAL_RUN_PREFIX: &str = "personal_run:";
pub(crate) const PERSONAL_RUN_MARKER: &str = "5";
pub(crate) const PERSONAL_CALLS_PREFIX: &str = "personal_calls:";
pub(crate) const PERSONAL_SUMMARY_PREFIX: &str = "personal_summary:";
pub(crate) const PERSONAL_COMPACTED_PREFIX: &str = "personal_compacted:";
pub(crate) const CURRENT_PERIOD_PREFIX: &str = "current_period:";
pub(crate) const FIRST_TARGET_DATE_KEY: &str = "first_target_date";

use crate::{
    infra::{fs::reject_redirects, locking::ReportLock},
    snapshots::SnapshotRef,
    types::{RunPhase, DEFAULT_SCOPE_ID, DEFAULT_TIMEZONE},
    ReportError,
};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

pub const SCHEMA: &str = include_str!("schema-v1.sql");

const SEARCH_DATABASE_ID_KEY: &str = "search_database_id_v1";
const SEARCH_REVISION_KEY: &str = "search_revision_v1";
pub(super) const SEARCH_REVISION_KEYS: [&str; 2] = [SEARCH_DATABASE_ID_KEY, SEARCH_REVISION_KEY];

pub(crate) struct ReportTable {
    pub(crate) name: &'static str,
    pub(crate) kind: &'static str,
    pub(super) key: &'static str,
}

pub(crate) const REPORT_TABLES: &[ReportTable] = &[
    ReportTable {
        name: "daily_reports",
        kind: "daily",
        key: "date",
    },
    ReportTable {
        name: "weekly_reports",
        kind: "weekly",
        key: "week_label",
    },
    ReportTable {
        name: "monthly_reports",
        kind: "monthly",
        key: "year_month",
    },
];

// A random revision also distinguishes divergent writes to two copies of the same backup.
pub(super) static SEARCH_REVISION_TRIGGERS: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
    let mut triggers = Vec::new();
    for report in REPORT_TABLES {
        let table = report.name;
        for event in ["INSERT", "UPDATE", "DELETE"] {
            let name = format!("search_revision_{table}_{}", event.to_ascii_lowercase());
            let sql = format!("CREATE TRIGGER {name} AFTER {event} ON {table} BEGIN UPDATE report_metadata SET value=lower(hex(randomblob(16))) WHERE key='{SEARCH_REVISION_KEY}'; END");
            triggers.push((name, sql));
        }
    }
    triggers
});

impl From<rusqlite::Error> for ReportError {
    fn from(_error: rusqlite::Error) -> Self {
        Self::new("REPORT_DATABASE_FAILED", "报告数据库操作失败")
    }
}

pub fn timestamp(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunRecord {
    pub run_id: String,
    pub scope_id: String,
    pub target_date: String,
    pub timezone: String,
    pub run_kind: String,
    pub context_json: String,
    pub config_fingerprint: String,
    pub input_fingerprint: Option<String>,
    pub publication_fingerprint: Option<String>,
    pub generation_id: String,
    pub regeneration_reason: Option<String>,
    pub phase: RunPhase,
    pub status: RunStatus,
    pub quality: Option<String>,
    pub snapshot_path: Option<String>,
    pub snapshot_sha256: Option<String>,
    pub report_json: Option<String>,
    pub markdown: Option<String>,
    pub output_path: Option<String>,
    pub expected_sha256: Option<String>,
    pub previous_sha256: Option<String>,
    pub previous_run_id: Option<String>,
    pub error_code: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
}

impl RunRecord {
    pub(crate) fn snapshot_reference(&self) -> Option<SnapshotRef> {
        snapshot_from_columns(
            self.snapshot_path.as_deref(),
            self.snapshot_sha256.as_deref(),
        )
    }
}

// Both columns must be present. SnapshotStore remains responsible for path and hash validation.
pub(super) fn snapshot_from_columns<T: Into<String>>(
    path: Option<T>,
    sha256: Option<T>,
) -> Option<SnapshotRef> {
    let (path, sha256) = path.zip(sha256)?;
    Some(SnapshotRef {
        path: path.into(),
        sha256: sha256.into(),
    })
}

pub(crate) fn query(
    conn: &Connection,
    sql: &str,
    values: impl rusqlite::Params,
) -> Result<Vec<Value>, ReportError> {
    query_without_text(conn, sql, values, &[])
}

pub(super) fn query_without_text(
    conn: &Connection,
    sql: &str,
    values: impl rusqlite::Params,
    omitted: &[&str],
) -> Result<Vec<Value>, ReportError> {
    let mut statement = conn.prepare(sql)?;
    let columns: Vec<_> = statement
        .column_names()
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let rows = statement.query_map(values, |row| {
        let mut object = serde_json::Map::new();
        for (index, name) in columns.iter().enumerate() {
            use rusqlite::types::ValueRef;
            let value = match row.get_ref(index)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(value) => json!(value),
                ValueRef::Real(value) => json!(value),
                ValueRef::Text(bytes) if omitted.contains(&name.as_str()) => {
                    std::str::from_utf8(bytes)?;
                    continue;
                }
                ValueRef::Text(_) => Value::String(row.get(index)?),
                ValueRef::Blob(_) => {
                    return Err(rusqlite::Error::InvalidColumnType(
                        index,
                        name.clone(),
                        rusqlite::types::Type::Blob,
                    ))
                }
            };
            object.insert(name.clone(), value);
        }
        Ok(Value::Object(object))
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

pub(super) fn schema_shape(
    conn: &Connection,
) -> Result<BTreeMap<String, (String, String)>, ReportError> {
    let mut statement =
        conn.prepare("SELECT name,type,sql FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'")?;
    let rows = statement.query_map([], |row| row.try_into())?;
    let mut shape = BTreeMap::new();
    for row in rows {
        let (name, kind, sql): (String, String, String) = row?;
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(ReportError::new(
                "REPORT_SCHEMA_UNSUPPORTED",
                "数据库对象名称不在支持范围",
            ));
        }
        if !(matches!(kind.as_str(), "table" | "index")
            || kind == "trigger"
                && SEARCH_REVISION_TRIGGERS
                    .iter()
                    .any(|(_, expected)| &sql == expected))
        {
            return Err(ReportError::new(
                "REPORT_SCHEMA_UNSUPPORTED",
                "数据库包含不支持的视图或触发器",
            ));
        }
        // A definition covers column order, constraints, foreign keys and index expressions.
        let definition = sql.split_whitespace().collect::<Vec<_>>().join(" ");
        shape.insert(name, (kind, definition));
    }
    Ok(shape)
}

#[derive(Debug, Clone)]
pub struct Store {
    pub path: PathBuf,
}

impl Store {
    pub fn open(path: &Path, now: DateTime<Utc>) -> Result<Self, ReportError> {
        let _lock = ReportLock::acquire(path, DEFAULT_SCOPE_ID, Duration::from_secs(5))?;
        Self::open_locked(path, now, &_lock)
    }

    pub fn open_locked(
        path: &Path,
        now: DateTime<Utc>,
        _lock: &ReportLock,
    ) -> Result<Self, ReportError> {
        let path = std::path::absolute(path)?;
        reject_redirects(&path, "REPORT_PATH_REDIRECTED")?;
        let store = Self { path };
        let mut conn = store.connection()?;
        // SQLite 在写事务开始时确定页大小。仅为空文件设置较大的页，减少大报告分页读写。
        if std::fs::metadata(&store.path)?.len() == 0 {
            conn.pragma_update(None, "page_size", 16_384)?;
        }
        let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )?;
        if count == 0 {
            transaction.execute_batch(SCHEMA)?;
            transaction.execute(
                "INSERT INTO report_schema_migrations(version,applied_at) VALUES (1,?)",
                [timestamp(now)],
            )?;
            transaction.execute(
                "INSERT INTO report_metadata(key,value) VALUES ('scope_id',?1),('timezone',?2)",
                [DEFAULT_SCOPE_ID, DEFAULT_TIMEZONE],
            )?;
        }
        let expected = Connection::open_in_memory()?;
        expected.execute_batch(SCHEMA)?;
        let shape = schema_shape(&transaction)?;
        let mut tracks_search = count == 0;
        let mut missing_triggers = Vec::new();
        for (name, sql) in SEARCH_REVISION_TRIGGERS.iter() {
            if shape.contains_key(name) {
                tracks_search = true;
                expected.execute_batch(sql)?;
            } else {
                missing_triggers.push(sql);
            }
        }
        if shape != schema_shape(&expected)? {
            return Err(ReportError::new(
                "REPORT_SCHEMA_UNSUPPORTED",
                "报告库结构不符合当前版本，未自动改表",
            ));
        }
        let current_version: bool = transaction.query_row(
            "SELECT count(*)=1 AND min(version)=1 FROM report_schema_migrations",
            [],
            |row| row.get(0),
        )?;
        if !current_version {
            return Err(ReportError::new(
                "REPORT_SCHEMA_UNSUPPORTED",
                "报告库版本不支持",
            ));
        }
        for (key, expected) in [
            ("scope_id", DEFAULT_SCOPE_ID),
            ("timezone", DEFAULT_TIMEZONE),
        ] {
            if metadata(&transaction, key)?.as_deref() != Some(expected) {
                return Err(ReportError::new(
                    "REPORT_SCOPE_MISMATCH",
                    "报告库业务范围不一致",
                ));
            }
        }
        // Retained releases require the exact old schema. Opening an unmarked historical
        // database must not install triggers that would prevent those releases reopening it.
        let existing_keys: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM report_metadata WHERE key IN (?1,?2)",
            SEARCH_REVISION_KEYS,
            |row| row.get(0),
        )?;
        let reset_revision = !missing_triggers.is_empty();
        let update_revision =
            (tracks_search || existing_keys > 0) && (reset_revision || existing_keys < 2);
        if update_revision {
            if reset_revision {
                for sql in missing_triggers {
                    transaction.execute_batch(sql)?;
                }
                // Rows may have changed while one or more triggers were absent.
                transaction.execute(
                    "DELETE FROM report_metadata WHERE key=?",
                    [SEARCH_REVISION_KEY],
                )?;
            }
            transaction.execute(
                "INSERT OR IGNORE INTO report_metadata(key,value) VALUES
                 (?1,lower(hex(randomblob(16)))), (?2,lower(hex(randomblob(16))))",
                SEARCH_REVISION_KEYS,
            )?;
        }
        finish_optional_write(transaction, count == 0 || update_revision)?;
        Ok(store)
    }

    pub fn connection(&self) -> Result<Connection, ReportError> {
        reject_redirects(&self.path, "REPORT_PATH_REDIRECTED")?;
        let conn = Connection::open(&self.path)?;
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(conn)
    }

    pub fn quick_check(&self) -> Result<bool, ReportError> {
        Ok(crate::infra::sqlite::quick_check(&self.connection()?))
    }
}

// 调用方可以保留连接做提交后回读，事务内只借用写权限。提交失败时不得交出调用 ID。
pub(super) fn write_transaction<T>(
    conn: &mut Connection,
    write: impl FnOnce(&Transaction<'_>) -> Result<T, ReportError>,
) -> Result<T, ReportError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = write(&tx)?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn finish_optional_write(tx: Transaction<'_>, changed: bool) -> Result<(), ReportError> {
    if changed {
        tx.commit()?;
    } else {
        tx.rollback()?;
    }
    Ok(())
}

pub(super) fn metadata(conn: &Connection, key: &str) -> Result<Option<String>, ReportError> {
    Ok(conn
        .query_row(
            "SELECT value FROM report_metadata WHERE key=?",
            [key],
            |row| row.get(0),
        )
        .optional()?)
}

// 调用计数、压缩摘要和正式版本指针必须与对应业务数据同一事务提交。
// 首次登记、仅插入和带条件的凭据更新各自保留原写入规则。
pub(super) fn upsert_metadata(
    tx: &Transaction<'_>,
    key: &str,
    value: &str,
) -> Result<(), ReportError> {
    tx.execute(
        "INSERT INTO report_metadata(key,value) VALUES (?,?)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [key, value],
    )?;
    Ok(())
}

pub(super) fn changed_one(changed: usize, code: &'static str) -> Result<(), ReportError> {
    if changed == 1 {
        Ok(())
    } else {
        Err(ReportError::new(code, "运行状态不允许此操作"))
    }
}
