use super::{
    terms,
    types::{index_error, Fragment},
};
use crate::ReportError;
use rusqlite::{params, Connection};
use std::{collections::BTreeMap, sync::LazyLock};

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

pub(super) fn has_metadata(index: &Connection) -> rusqlite::Result<bool> {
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

pub(super) fn prepare_metadata(index: &rusqlite::Transaction<'_>) -> Result<(), ReportError> {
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

pub(super) fn enable_compaction(index: &Connection) -> Result<(), ReportError> {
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

pub(super) fn remove_guards(index: &Connection) -> rusqlite::Result<()> {
    for name in GUARDS.keys() {
        index.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}"))?;
    }
    Ok(())
}

pub(super) fn guard_changes(index: &Connection) -> rusqlite::Result<()> {
    for sql in GUARDS.values() {
        index.execute_batch(sql)?;
    }
    Ok(())
}

pub(super) fn initialize(index: &Connection) -> Result<(), ReportError> {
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

pub(super) fn optimize(index: &Connection) -> rusqlite::Result<()> {
    for &(table, _, _) in INDEXES {
        index.execute(
            &format!("INSERT INTO {table}({table}) VALUES('optimize')"),
            [],
        )?;
    }
    Ok(())
}

pub(super) fn delete_report(index: &Connection, kind: &str, key: &str) -> rusqlite::Result<()> {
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

pub(super) fn insert_report(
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
