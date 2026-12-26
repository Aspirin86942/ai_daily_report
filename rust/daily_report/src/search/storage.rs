use super::{
    terms,
    types::{
        index_error, source_error, valid_location, Fragment, IndexSummary, SEARCH_INDEX_ERROR,
    },
};
use crate::{
    infra::sqlite::{open_read_write_index, uses_utf8},
    ReportError,
};
use rusqlite::{
    params, Connection, ErrorCode, OptionalExtension, Statement, Transaction, TransactionBehavior,
};
use std::{collections::BTreeMap, path::Path, sync::LazyLock, time::Duration};

const INDEX_VERSION: &str = "7";
const SOURCE_REVISION: &str = "source_revision";
const CHECKED_REVISION: &str = "checked_revision";
const CONTEXT_RANGES_REVISION: &str = "context_ranges_revision";
const SCHEMA_VERSION: &str = "schema_version";

pub(super) fn open_index(path: &Path, reports: &Path) -> Result<Connection, ReportError> {
    let index = open_read_write_index(path, SEARCH_INDEX_ERROR, index_error)?;
    let identity = |file| {
        daily_parsers::discovery::file_identity_sha256(&file)
            .ok_or_else(|| index_error("无法核对数据库文件身份"))
    };
    let source = identity(std::fs::File::open(reports).map_err(source_error)?)?;
    if identity(std::fs::File::open(path).map_err(index_error)?)? == source {
        return Err(index_error("检索索引与报告库指向同一文件"));
    }
    Ok(index)
}

// 旧索引只缺范围校验时，已有的读事务可直接回答查询。不能为了缓存校验结果等待写锁。
pub(super) fn try_upgrade(index: &mut Connection) -> rusqlite::Result<Option<Transaction<'_>>> {
    if index.is_readonly("main")? {
        return Ok(None);
    }
    index.busy_timeout(Duration::ZERO)?;
    match index.transaction_with_behavior(TransactionBehavior::Immediate) {
        Ok(tx) => Ok(Some(tx)),
        Err(e)
            if matches!(
                e.sqlite_error_code(),
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked | ErrorCode::ReadOnly)
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

pub(super) fn open_writer(path: &Path, reports: &Path) -> Result<Connection, ReportError> {
    let index = open_index(path, reports)?;
    index
        .busy_timeout(Duration::from_secs(30))
        .map_err(index_error)?;
    index
        .execute_batch("PRAGMA mmap_size=134217728; PRAGMA synchronous=NORMAL")
        .map_err(index_error)?;
    enable_compaction(&index)?;
    Ok(index)
}

pub(super) fn cached_revision(
    index: &Connection,
) -> rusqlite::Result<Option<(String, Option<String>)>> {
    if !has_metadata(index)? {
        return Ok(None);
    }
    index
        .query_row(
            "SELECT r.value,(SELECT value FROM index_meta WHERE key=?2)
             FROM index_meta r, index_meta s
             WHERE r.key=?3 AND s.key=?4 AND s.value=?1",
            [
                INDEX_VERSION,
                CHECKED_REVISION,
                SOURCE_REVISION,
                SCHEMA_VERSION,
            ],
            |row| row.try_into(),
        )
        .optional()
}

// 旧程序重建派生表会更新索引的 schema_version，却保留未知元数据和源库修订号。
fn range_revision(index: &Connection, revision: Option<&str>) -> rusqlite::Result<Option<String>> {
    revision
        .map(|source| {
            index.query_one("PRAGMA main.schema_version", [], |row| {
                Ok(format!("{source}:{}", row.get::<_, i64>(0)?))
            })
        })
        .transpose()
}

// 旧 v7 可能在借用共享标题时写入无效区间，正文和原句均会误命中。
// 缺少同修订的校验记录时，在计数和排序之前检查，不能只修改结果页。
pub(super) fn ranges_verified(index: &Connection, trusted: Option<&str>) -> rusqlite::Result<bool> {
    let Some(proof) = range_revision(index, trusted)? else {
        return Ok(false);
    };
    index
        .prepare("SELECT 1 FROM index_meta WHERE key=? AND value=?")?
        .exists([CONTEXT_RANGES_REVISION, &proof])
}

pub(super) fn valid_locations(index: &Connection) -> rusqlite::Result<bool> {
    let mut select = index.prepare("SELECT location FROM fragments WHERE location IS NOT NULL")?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        if !valid_location(row.get_ref(0)?.as_str()?) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn index_metadata(index: &Connection) -> rusqlite::Result<BTreeMap<String, String>> {
    let mut stmt = index.prepare("SELECT key, value FROM index_meta")?;
    let rows = stmt.query_map([], |row| row.try_into())?;
    rows.collect()
}

/// 索引更新始终绑定最初检查过归属的写事务，修订号只在片段及统计全部就绪后写回。
pub(super) struct IndexUpdate<'a> {
    index: &'a Connection,
    metadata: BTreeMap<String, String>,
    pub(super) force: bool,
    restore_guards: bool,
}

impl<'a> IndexUpdate<'a> {
    pub(super) fn begin(index: &'a Transaction<'_>, reindex: bool) -> Result<Self, ReportError> {
        prepare_metadata(index)?;
        let metadata = index_metadata(index).map_err(index_error)?;
        let guarded = guarded(index).map_err(index_error)?;
        let verify_legacy =
            !guarded || metadata.get(SOURCE_REVISION) != metadata.get(CHECKED_REVISION);
        let trusted = metadata.get(SOURCE_REVISION).filter(|_| !verify_legacy);
        let force = reindex
            || metadata.get(SCHEMA_VERSION).map(String::as_str) != Some(INDEX_VERSION)
            || !intact(index, verify_legacy).map_err(index_error)?
            || !(ranges_verified(index, trusted.map(String::as_str)).map_err(index_error)?
                || valid_locations(index).map_err(index_error)?);
        let restore_guards = force || !guarded;
        if restore_guards {
            remove_guards(index).map_err(index_error)?;
        }
        Ok(Self {
            index,
            metadata,
            force,
            restore_guards,
        })
    }

    pub(super) fn revisions(&self) -> (Option<&str>, Option<&str>) {
        let value = |key: &str| self.metadata.get(key).map(String::as_str);
        (value(SOURCE_REVISION), value(CHECKED_REVISION))
    }

    pub(super) fn reports(&self) -> Result<ReportRegistry<'_>, ReportError> {
        let previous = if self.force {
            initialize(self.index)?;
            BTreeMap::new()
        } else {
            self.index
                .prepare("SELECT kind, report_key, raw_sha256 FROM indexed_reports")
                .map_err(index_error)?
                .query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))
                .map_err(index_error)?
                .collect::<Result<_, _>>()
                .map_err(index_error)?
        };
        let utf8 = uses_utf8(self.index).map_err(index_error)?;
        let upsert = self.index.prepare(
            "INSERT INTO indexed_reports(kind,report_key,raw_sha256,fragments) VALUES (?1,?2,?3,?4)
             ON CONFLICT(kind,report_key) DO UPDATE SET raw_sha256=excluded.raw_sha256,fragments=excluded.fragments"
        ).map_err(index_error)?;
        Ok(ReportRegistry {
            update: self,
            previous,
            utf8,
            upsert,
            summary: IndexSummary {
                index_rebuilt: self.force,
                ..Default::default()
            },
        })
    }

    fn record_summary(
        &self,
        mut summary: IndexSummary,
        latest: Option<String>,
        tables: String,
    ) -> Result<IndexSummary, ReportError> {
        let current = [
            (SCHEMA_VERSION, INDEX_VERSION.to_owned()),
            ("source_count", summary.source_count.to_string()),
            ("source_max_updated_at", latest.unwrap_or_default()),
            ("source_tables", tables),
            ("indexed_fragments", summary.indexed_fragments.to_string()),
            ("skipped_reports", summary.skipped_reports.to_string()),
        ];
        summary.index_rebuilt |= current
            .iter()
            .any(|(k, v)| self.metadata.get(*k) != Some(v));
        if summary.index_rebuilt {
            let mut set = self.index.prepare(
                "INSERT INTO index_meta(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value"
            ).map_err(index_error)?;
            for (key, value) in current {
                set.execute(params![key, value]).map_err(index_error)?;
            }
        }
        Ok(summary)
    }

    pub(super) fn finish(self, revision: Option<&str>) -> Result<(), ReportError> {
        if self.restore_guards {
            guard_changes(self.index).map_err(index_error)?;
        }
        // 旧版增量同步也会先使片段计数失效。沿用这一步清除范围校验，
        // 不改 v7 的九个保护触发器，回滚旧程序后仍能识别并共用索引。
        let guard = format!(
            "CREATE TRIGGER invalidate_context_ranges
             AFTER DELETE ON index_meta WHEN OLD.key='indexed_fragments'
             BEGIN DELETE FROM index_meta WHERE key='{CONTEXT_RANGES_REVISION}'; END"
        );
        if !self
            .index
            .prepare("SELECT 1 FROM sqlite_schema WHERE type='trigger' AND sql=?")
            .map_err(index_error)?
            .exists([&guard])
            .map_err(index_error)?
        {
            self.index
                .execute_batch("DROP TRIGGER IF EXISTS invalidate_context_ranges")
                .map_err(index_error)?;
            self.index.execute_batch(&guard).map_err(index_error)?;
        }
        let ranges = range_revision(self.index, revision).map_err(index_error)?;
        for (key, revision) in [
            (SOURCE_REVISION, revision),
            (CHECKED_REVISION, revision),
            (CONTEXT_RANGES_REVISION, ranges.as_deref()),
        ] {
            if self.metadata.get(key).map(String::as_str) != revision {
                match revision {
                    Some(value) => self.index.execute(
                        "INSERT OR REPLACE INTO index_meta(key,value) VALUES (?,?)",
                        [key, value],
                    ),
                    None => self
                        .index
                        .execute("DELETE FROM index_meta WHERE key=?", [key]),
                }
                .map_err(index_error)?;
            }
        }
        Ok(())
    }
}

/// 一次扫描中未被命中的旧登记留到最后再删除，避免在源库读取失败时提前认定报告已删除。
pub(super) struct ReportRegistry<'a> {
    update: &'a IndexUpdate<'a>,
    previous: BTreeMap<(String, String), String>,
    utf8: bool,
    upsert: Statement<'a>,
    summary: IndexSummary,
}

impl ReportRegistry<'_> {
    pub(super) fn sync(
        &mut self,
        kind: &str,
        key: &str,
        hash: &str,
        extract: impl FnOnce() -> Vec<Fragment>,
    ) -> rusqlite::Result<()> {
        self.summary.source_rows_read += 1;
        let old = if self.previous.is_empty() {
            None
        } else {
            self.previous.remove(&(kind.to_owned(), key.to_owned()))
        };
        if old.as_deref() == Some(hash) {
            return Ok(());
        }
        let index = self.update.index;
        self.summary.index_rebuilt = true;
        if old.is_some() {
            delete_report(index, kind, key)?;
        }
        // 未变报告无需提取，内容不可索引的报告也必须保留新哈希和零片段登记。
        let fragments = extract();
        self.upsert
            .execute(params![kind, key, hash, fragments.len() as i64])?;
        if !fragments.is_empty() {
            insert_report(index, kind, key, fragments, self.utf8)?;
        }
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        count: i64,
        latest: Option<String>,
        tables: String,
    ) -> Result<IndexSummary, ReportError> {
        let index = self.update.index;
        for (kind, key) in self.previous.into_keys() {
            self.summary.index_rebuilt = true;
            delete_report(index, &kind, &key).map_err(index_error)?;
            index
                .execute(
                    "DELETE FROM indexed_reports WHERE kind=?1 AND report_key=?2",
                    params![kind, key],
                )
                .map_err(index_error)?;
        }
        if self.update.force {
            optimize(index).map_err(index_error)?;
        }
        self.summary.source_count = count;
        (self.summary.indexed_fragments, self.summary.skipped_reports) = index.query_one(
            "SELECT coalesce(sum(fragments),0),count(*) FILTER (WHERE fragments=0) FROM indexed_reports",
            [],
            |row| row.try_into(),
        ).map_err(index_error)?;
        self.update.record_summary(self.summary, latest, tables)
    }
}

const ORDINARY: &str = "title,body,nul_title,nul_body,raw_title,raw_body,padding";
const LITERAL: &str = "literals,padding";
const INDEXES: &[(&str, &str, &str)] = &[
    ("report_search", "search_content", ORDINARY),
    ("report_phrases", "phrase_content", LITERAL),
];

const META: &str = "key:1,value:0";
const REGISTRY: &str = "kind:1,report_key:2,raw_sha256:0,fragments:0";
const FRAGMENTS: &str =
    "id:1,kind:0,report_key:0,title:0,body:0,sources:0,location:0,ordinary_pad:0,literal_pad:0";
const PARTS: &str = "fragment_id:1,ordinal:2,start:0,size:0,literal:0";

fn layout(index: &Connection, name: &str) -> rusqlite::Result<Option<String>> {
    index.query_one(
        "SELECT group_concat(name||':'||pk, ',' ORDER BY cid) FROM pragma_table_info(?)",
        [name],
        |row| row.get(0),
    )
}

fn has_metadata(index: &Connection) -> rusqlite::Result<bool> {
    Ok(layout(index, "index_meta")?.as_deref() == Some(META))
}

fn check_owner(index: &Connection) -> Result<Vec<String>, ReportError> {
    let mut stmt = index
        .prepare(
            "SELECT type,name,lower(sql) FROM main.sqlite_schema
         WHERE type IN ('table','view') AND name NOT GLOB 'sqlite_*'",
        )
        .map_err(index_error)?;
    let mut rows = stmt.query([]).map_err(index_error)?;
    let mut empty = true;
    let mut fts = false;
    let mut meta = false;
    let mut registry = false;
    let mut fragments = false;
    let mut parts = false;
    let mut malformed = Vec::new();
    while let Some(row) = rows.next().map_err(index_error)? {
        empty = false;
        let kind: String = row.get(0).map_err(index_error)?;
        let name: String = row.get(1).map_err(index_error)?;
        let valid = |expected| {
            layout(index, &name)
                .map(|l| l.as_deref() == Some(expected))
                .map_err(index_error)
        };
        match (kind.as_str(), name.as_str()) {
            ("table", "index_meta" | "indexed_reports") => {
                let (seen, expected) = if name == "index_meta" {
                    (&mut meta, META)
                } else {
                    (&mut registry, REGISTRY)
                };
                *seen = valid(expected)?;
                if !*seen {
                    if index
                        .prepare(&format!("SELECT 1 FROM {name} LIMIT 1"))
                        .and_then(|mut statement| statement.exists([]))
                        .map_err(index_error)?
                    {
                        return Err(index_error("拒绝删除含数据的未知表"));
                    }
                    malformed.push(name);
                }
            }
            ("table", "fragments") if valid(FRAGMENTS)? => fragments = true,
            ("table", "literal_parts") if valid(PARTS)? => parts = true,
            ("view", "search_content" | "phrase_content") => (),
            ("table", "report_search" | "report_phrases") => {
                let sql: String = row.get(2).map_err(index_error)?;
                let signature = if name == "report_search" {
                    sql.contains("content='search_content'")
                        || [
                            "report_key",
                            "report_label",
                            "report_date",
                            "sources",
                            "trigram",
                        ]
                        .iter()
                        .all(|s| sql.contains(s))
                } else {
                    sql.contains("literals")
                        && (sql.contains("content='phrase_content'") || sql.contains("trigram"))
                };
                if !sql.starts_with("create virtual table ")
                    || !sql.contains("using fts5")
                    || !signature
                {
                    return Err(index_error("无法确认全文索引的归属"));
                }
                fts |= name == "report_search";
            }
            ("table", shadow)
                if INDEXES.iter().any(|(table, _, _)| {
                    matches!(
                        shadow.strip_prefix(table),
                        Some("_data" | "_idx" | "_content" | "_docsize" | "_config")
                    )
                }) => {}
            _ => return Err(index_error("拒绝写入包含非检索对象的数据库")),
        }
    }
    if empty {
        empty = index
            .query_one(
                "SELECT application_id=0 AND user_version=0 FROM pragma_application_id,pragma_user_version",
                [],
                |row| row.get(0),
            )
            .map_err(index_error)?;
    }
    if empty || (fts && meta) || (fragments && parts && (fts || registry)) {
        return Ok(malformed);
    }
    Err(index_error("无法确认检索索引的归属"))
}

fn prepare_metadata(index: &rusqlite::Transaction<'_>) -> Result<(), ReportError> {
    for table in check_owner(index)? {
        index
            .execute_batch(&format!("DROP TABLE {table}"))
            .map_err(index_error)?;
    }
    index
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS index_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL)",
        )
        .map_err(index_error)
}

fn enable_compaction(index: &Connection) -> Result<(), ReportError> {
    let layout = |db: &Connection| -> rusqlite::Result<(u32, u8)> {
        db.query_one(
            "SELECT page_size,auto_vacuum FROM pragma_page_size,pragma_auto_vacuum",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    };
    // Larger pages keep the external-content rows and FTS segments together.
    // FULL gives old-index space back in the same commit as the new contents.
    if layout(index).map_err(index_error)? != (16_384, 1) {
        check_owner(index)?;
        index
            .execute_batch("PRAGMA page_size=16384; PRAGMA auto_vacuum=FULL")
            .map_err(index_error)?;
        if layout(index).map_err(index_error)? != (16_384, 1) {
            index.execute_batch("VACUUM").map_err(index_error)?;
        }
    }
    Ok(())
}

pub(super) fn intact(index: &Connection, verify_legacy: bool) -> rusqlite::Result<bool> {
    let complete: bool = index.query_one(
        "SELECT count(*)=17 FROM sqlite_schema WHERE name IN (
         'indexed_reports','fragments','literal_parts','fragment_report','fragment_order',
         'search_content','phrase_content','report_search','report_phrases',
         'report_search_docsize','report_phrases_docsize',
         'report_search_config','report_search_data','report_search_idx',
         'report_phrases_config','report_phrases_data','report_phrases_idx')",
        [],
        |row| row.get(0),
    )?;
    if !complete {
        return Ok(false);
    }
    if !index.query_one(
        "SELECT EXISTS(
            SELECT 1 FROM index_meta r, index_meta f
            WHERE r.key='source_count' AND f.key='indexed_fragments'
              AND r.value=(SELECT count(*) FROM indexed_reports)
              AND f.value=(SELECT count(*) FROM fragments)
              AND f.value=(SELECT count(*) FROM report_search_docsize)
              AND f.value=(SELECT count(*) FROM report_phrases_docsize))",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    if !verify_legacy {
        return Ok(true);
    }
    let linked: bool = index.query_one(
        "SELECT NOT EXISTS(
            SELECT 1 FROM indexed_reports r WHERE r.fragments != (
                SELECT count(*) FROM fragments f WHERE f.kind=r.kind AND f.report_key=r.report_key))
          AND NOT EXISTS(
            SELECT 1 FROM fragments f WHERE NOT EXISTS(
                SELECT 1 FROM indexed_reports r WHERE r.kind=f.kind AND r.report_key=f.report_key)
            OR NOT EXISTS(SELECT 1 FROM literal_parts l WHERE l.fragment_id=f.id))",
        [],
        |r| r.get(0),
    )?;
    if linked {
        for (table, _, _) in INDEXES {
            match index.execute(
                &format!("INSERT INTO {table}({table},rank) VALUES('integrity-check',1)"),
                [],
            ) {
                Err(rusqlite::Error::SqliteFailure(e, _))
                    if e.code == rusqlite::ErrorCode::DatabaseCorrupt =>
                {
                    return Ok(false)
                }
                result => {
                    result?;
                }
            }
        }
    }
    Ok(linked)
}

static GUARDS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    let mut guards = BTreeMap::new();
    for table in ["indexed_reports", "fragments", "literal_parts"] {
        for op in ["INSERT", "UPDATE", "DELETE"] {
            let columns = if table == "indexed_reports" && op == "UPDATE" {
                " OF kind,report_key,fragments"
            } else {
                ""
            };
            let name = format!("search_v7_guard_{table}_{op}");
            let sql = format!("CREATE TRIGGER {name} AFTER {op}{columns} ON {table} BEGIN DELETE FROM index_meta WHERE key='indexed_fragments'; END");
            guards.insert(name, sql);
        }
    }
    guards
});

pub(super) fn guarded(index: &Connection) -> rusqlite::Result<bool> {
    let mut stmt = index.prepare("SELECT name,sql FROM sqlite_schema WHERE type='trigger' AND name GLOB 'search_v7_guard_*' ORDER BY name")?;
    let mut rows = stmt.query([])?;
    for (name, sql) in GUARDS.iter() {
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        if row.get_ref(0)?.as_str()? != name || row.get_ref(1)?.as_str()? != sql {
            return Ok(false);
        }
    }
    Ok(true)
}

fn remove_guards(index: &Connection) -> rusqlite::Result<()> {
    for name in GUARDS.keys() {
        index.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}"))?;
    }
    Ok(())
}

fn guard_changes(index: &Connection) -> rusqlite::Result<()> {
    for sql in GUARDS.values() {
        index.execute_batch(sql)?;
    }
    Ok(())
}

fn initialize(index: &Connection) -> Result<(), ReportError> {
    let available = index
        .query_one("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| {
            r.get::<_, bool>(0)
        })
        .map_err(index_error)?;
    if !available {
        return Err(ReportError::new(
            "SEARCH_FTS5_UNAVAILABLE",
            "当前 SQLite 未启用 FTS5，无法建立历史报告检索索引",
        ));
    }
    index.execute_batch(
        "DROP TABLE IF EXISTS report_phrases;
         DROP TABLE IF EXISTS report_search;
         DROP VIEW IF EXISTS phrase_content;
         DROP VIEW IF EXISTS search_content;
         DROP TABLE IF EXISTS literal_parts;
         DROP TABLE IF EXISTS fragments;
         CREATE TABLE IF NOT EXISTS indexed_reports(
             kind TEXT NOT NULL, report_key TEXT NOT NULL, raw_sha256 TEXT NOT NULL,
             fragments INTEGER NOT NULL, PRIMARY KEY(kind,report_key)
         ) WITHOUT ROWID;
         DELETE FROM indexed_reports;
         CREATE TABLE fragments(
             id INTEGER PRIMARY KEY, kind TEXT NOT NULL, report_key TEXT NOT NULL,
             title TEXT NOT NULL, body TEXT NOT NULL, sources TEXT NOT NULL, location TEXT,
             ordinary_pad INTEGER NOT NULL, literal_pad INTEGER NOT NULL
         );
         CREATE TABLE literal_parts(
             fragment_id INTEGER NOT NULL, ordinal INTEGER NOT NULL, start INTEGER, size INTEGER, literal TEXT,
             PRIMARY KEY(fragment_id,ordinal)
         ) WITHOUT ROWID;
         CREATE INDEX fragment_report ON fragments(kind,report_key);
         CREATE INDEX fragment_order ON fragments(id,kind,report_key);
         CREATE VIEW search_content AS SELECT id,
             CASE WHEN NOT instr(title,char(30)||'0') THEN title END AS title,
             CASE WHEN NOT instr(body,char(30)||'0') THEN body END AS body,
             CASE WHEN instr(title,char(30)||'0') THEN title END AS nul_title,
             CASE WHEN instr(body,char(30)||'0') THEN body END AS nul_body,
             CASE WHEN instr(title,char(30)||'0') THEN replace(title,char(30)||'0'||char(31),'') END AS raw_title,
             CASE WHEN instr(body,char(30)||'0') THEN replace(body,char(30)||'0'||char(31),'') END AS raw_body,
             replace(hex(zeroblob(ordinary_pad)), '00', 'x'||char(31)) AS padding FROM fragments;
         CREATE VIEW phrase_content AS SELECT f.id,
             (SELECT group_concat(coalesce(p.literal,
                 CAST(substr(CAST(f.body AS BLOB),p.start+1,p.size) AS TEXT)),
                 char(31)||char(30)||'|'||char(31) ORDER BY p.ordinal)
              FROM literal_parts p WHERE p.fragment_id=f.id) AS literals,
             replace(hex(zeroblob(literal_pad)), '00', 'x'||char(31)) AS padding FROM fragments f;"
    ).map_err(index_error)?;
    // Every scalar is a token, including spaces and punctuation. The separator
    // never occurs inside a token. unicode61 and trigram use SQLite's same fold.
    // Buffer more postings during a fresh build, reducing the number of segments to merge.
    for &(table, view, columns) in INDEXES {
        index.execute_batch(&format!(
            "CREATE VIRTUAL TABLE {table} USING fts5({columns},content='{view}',content_rowid='id',
             tokenize=\"unicode61 remove_diacritics 0 categories 'L* M* N* P* S* Z* C*' separators '\x1f'\");
             INSERT INTO {table}({table},rank) VALUES('hashsize',16777216)"
        )).map_err(index_error)?;
    }
    Ok(())
}

fn optimize(index: &Connection) -> rusqlite::Result<()> {
    for &(table, _, _) in INDEXES {
        index.execute(
            &format!("INSERT INTO {table}({table}) VALUES('optimize')"),
            [],
        )?;
    }
    Ok(())
}

fn delete_report(index: &Connection, kind: &str, key: &str) -> rusqlite::Result<()> {
    for &(table, view, columns) in INDEXES {
        index
            .prepare_cached(&format!(
                "INSERT INTO {table}({table},rowid,{columns}) SELECT 'delete',id,{columns}
             FROM {view} WHERE id IN (SELECT id FROM fragments WHERE kind=?1 AND report_key=?2)"
            ))?
            .execute(params![kind, key])?;
    }
    index.execute("DELETE FROM literal_parts WHERE fragment_id IN (SELECT id FROM fragments WHERE kind=?1 AND report_key=?2)", params![kind, key])?;
    index.execute(
        "DELETE FROM fragments WHERE kind=?1 AND report_key=?2",
        params![kind, key],
    )?;
    Ok(())
}

// v5 BM25 used the combined trigram lengths of the raw and framed fields.
// Preserve that exact length with a non-queryable column of repeated tokens.
fn ordinary_padding(raw: &str, encoded: &str, has_nul: bool) -> usize {
    let missing = raw.chars().filter(|&c| c != '\0').take(2).count();
    encoded.chars().count().saturating_sub(2)
        - missing
        - if has_nul { raw.chars().count() } else { 0 }
}

fn insert_report(
    index: &Connection,
    kind: &str,
    key: &str,
    fragments: Vec<Fragment>,
    utf8: bool,
) -> rusqlite::Result<()> {
    let mut insert_fragment = index.prepare_cached(
        "INSERT INTO fragments(kind,report_key,title,body,sources,location,ordinary_pad,literal_pad)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)"
    )?;
    // Match the external-content views exactly. On insertion these fields are
    // already in memory, including the literals whose storage is just a BLOB offset.
    let mut ordinary = index.prepare_cached(
        "INSERT INTO report_search(rowid,title,body,nul_title,nul_body,raw_title,raw_body,padding)
         VALUES(?,?,?,?,?,?,?,?)",
    )?;
    let mut phrases =
        index.prepare_cached("INSERT INTO report_phrases(rowid,literals,padding) VALUES(?,?,?)")?;
    let mut insert_part = index.prepare_cached(
        "INSERT INTO literal_parts(fragment_id,ordinal,start,size,literal) VALUES(?,?,?,?,?)",
    )?;
    for fragment in fragments {
        let title = terms::encode(&fragment.title);
        let body = terms::encode(&fragment.body);
        let title_nul = fragment.title.as_bytes().contains(&0);
        let body_nul = fragment.body.as_bytes().contains(&0);
        let ordinary_pad = ordinary_padding(&fragment.title, &title, title_nul)
            + ordinary_padding(&fragment.body, &body, body_nul);
        let literals = fragment.literals.trim_matches(terms::BOUNDARY);
        let separators = literals
            .bytes()
            .filter(|&b| b == terms::BOUNDARY as u8)
            .count();
        let literal_pad = literals.chars().count().saturating_sub(separators + 1);
        let id = insert_fragment.insert(params![
            kind,
            key,
            title,
            body,
            fragment.sources,
            fragment.location.map(|v| v.to_string()),
            ordinary_pad as i64,
            literal_pad as i64
        ])?;
        ordinary.execute(params![
            id,
            (!title_nul).then_some(&title),
            (!body_nul).then_some(&body),
            title_nul.then_some(&title),
            body_nul.then_some(&body),
            title_nul.then(|| title.replace("\x1e0\x1f", "")),
            body_nul.then(|| body.replace("\x1e0\x1f", "")),
            "x\x1f".repeat(ordinary_pad),
        ])?;
        let literal_text =
            (!literals.is_empty()).then(|| literals.replace("\x1f\x1f", "\x1f\x1e|\x1f"));
        phrases.execute(params![id, literal_text, "x\x1f".repeat(literal_pad)])?;

        let range_body = if utf8 { body.as_str() } else { "" };
        let mut cursor = 0;
        for (i, part) in literals
            .split("\x1f\x1f")
            .filter(|s| !s.is_empty())
            .enumerate()
        {
            let start = range_body[cursor..]
                .find(part)
                .map(|n| cursor + n)
                .or_else(|| range_body.find(part));
            if let Some(start) = start {
                cursor = start + part.len();
            }
            insert_part.execute(params![
                id,
                i as i64,
                start.map(|v| v as i64),
                start.map(|_| part.len() as i64),
                start.is_none().then_some(part)
            ])?;
        }
    }
    Ok(())
}
