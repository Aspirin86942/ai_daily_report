use super::{terms, types::SearchOptions};
use crate::types::SearchKind;
use rusqlite::{params, params_from_iter, Connection, Row};
use serde_json::{json, Value};
use std::cmp::Reverse;

const SNIPPET_BATCH: usize = 8;

struct Query {
    expression: String,
    short: Option<String>,
    original: bool,
    phrase: bool,
    snippet_db: Option<Connection>,
}

impl Query {
    fn prepare_snippet(
        &mut self,
        row: &Row<'_>,
        position: usize,
        title: &str,
        encoded_title: &str,
        encoded_body: &str,
    ) -> rusqlite::Result<Option<String>> {
        if let Some(hit) = self.short.as_ref().and_then(|needle| {
            like_snippet(encoded_body, needle).or_else(|| like_snippet(encoded_title, needle))
        }) {
            return Ok(Some(hit));
        }
        // Render only the winning rows. Native trigram snippet windows and the
        // original highlight offsets remain byte-compatible with v5.
        if self.snippet_db.is_none() {
            let db = Connection::open_in_memory()?;
            db.execute_batch(
                "CREATE VIRTUAL TABLE excerpt USING fts5(a,b,tokenize='trigram');
                 SAVEPOINT snippet",
            )?;
            self.snippet_db = Some(db);
        }
        let db = self.snippet_db.as_ref().unwrap();
        let mut decoded;
        let raw_title;
        let (a, b) = if self.phrase {
            let pieces = row.get_ref(7)?.as_str()?;
            decoded = format!("\x1f{}\x1f", pieces.replace("\x1f\x1e|\x1f", "\x1f\x1f"));
            (decoded.as_str(), "")
        } else if self.original {
            decoded = terms::decode(encoded_body);
            if decoded.contains('\0') {
                decoded.retain(|c| c != '\0');
            }
            let title = if title.contains('\0') {
                raw_title = title.replace('\0', "");
                &raw_title
            } else {
                title
            };
            (title, decoded.as_str())
        } else {
            (encoded_title, encoded_body)
        };
        db.prepare_cached("INSERT INTO excerpt(rowid,a,b) VALUES(?,?,?)")?
            .execute(params![position as i64, a, b])?;
        Ok(None)
    }

    fn fill_snippets(&self, hits: &mut [Value], pending: usize) -> rusqlite::Result<()> {
        if pending == 0 {
            return Ok(());
        }
        let db = self.snippet_db.as_ref().unwrap();
        let tokens = if self.original { 40 } else { 64 };
        let mut select = db.prepare_cached(
            "SELECT rowid,snippet(excerpt,-1,'[',']','…',?) FROM excerpt WHERE excerpt MATCH ?",
        )?;
        let mut rows = select.query(params![tokens, self.expression])?;
        let mut filled = 0;
        while let Some(row) = rows.next()? {
            let position = row.get::<_, u32>(0)? as usize;
            let snippet: String = row.get(1)?;
            hits[position]["snippet"] = Value::String(if self.original {
                snippet
            } else {
                terms::decode(&snippet)
            });
            filled += 1;
        }
        if filled != pending {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        db.execute_batch("ROLLBACK TO snippet")
    }
}

pub(super) fn search(
    index: &Connection,
    args: &SearchOptions<'_>,
    text: &str,
    index_rebuilt: bool,
    source_rows_read: u64,
    verify_page: bool,
) -> rusqlite::Result<Value> {
    let short = (!args.phrase && text.chars().nth(2).is_none()).then(|| terms::encode(text));
    let original = !args.phrase
        && short.is_none()
        && !text.contains(char::is_whitespace)
        && !text.contains('\0');
    let expression = short
        .as_deref()
        .map(terms::quote)
        .unwrap_or_else(|| terms::expression(text, args.phrase));
    let (total, ids) = ranked_page(index, args, &expression, original)?;
    let results = if ids.is_empty() {
        Vec::new()
    } else {
        Query {
            expression: if original {
                terms::quote(text)
            } else {
                expression
            },
            short,
            original,
            phrase: args.phrase,
            snippet_db: None,
        }
        .results(index, &ids, verify_page)?
    };
    let mut output = json!({
        "query": text, "total": total, "index_rebuilt": index_rebuilt,
        "source_rows_read": source_rows_read
    });
    output["results"] = Value::Array(results);
    Ok(output)
}

fn ranked_page(
    index: &Connection,
    args: &SearchOptions<'_>,
    expression: &str,
    original: bool,
) -> rusqlite::Result<(i64, Vec<i64>)> {
    let (table, ranking) = if args.phrase {
        ("report_phrases", "bm25(report_phrases,1,0)")
    } else {
        ("report_search", "bm25(report_search,4,1,4,1,4,1,0)")
    };
    let mut parameters = Vec::new();
    let mut filters = Vec::new();
    let dated = args.from.is_some() || args.to.is_some();
    match args.kind {
        SearchKind::All if !dated => {}
        SearchKind::Daily | SearchKind::All => filters.push("f.kind='daily'".to_owned()),
        _ if dated => return Ok((0, Vec::new())),
        SearchKind::Weekly => filters.push("f.kind='weekly'".to_owned()),
        SearchKind::Monthly => filters.push("f.kind='monthly'".to_owned()),
    }
    for (op, date) in [(">=", args.from), ("<=", args.to)] {
        if let Some(date) = date {
            parameters.push(date.to_string());
            filters.push(format!("f.report_key {op} ?{}", parameters.len()));
        }
    }
    let mut rowids = String::new();
    if args.from.is_some() && args.to.is_some() {
        const PROBE: i64 = 1024;
        let range = format!(
            "SELECT coalesce(min(id),1),coalesce(max(id),0),count(*) FROM (
                 SELECT id FROM fragments f WHERE {} LIMIT {PROBE}
             )",
            filters.join(" AND ")
        );
        let (lo, hi, count): (i64, i64, i64) =
            index.query_one(&range, params_from_iter(&parameters), |r| r.try_into())?;
        if count == 0 {
            return Ok((0, Vec::new()));
        }
        if count < PROBE {
            if hi.checked_sub(lo) == Some(count - 1) {
                filters.clear();
                parameters.clear();
            }
            rowids = format!(" AND {table}.rowid BETWEEN {lo} AND {hi}");
        }
    }
    if let Some(source) = args.source {
        let escaped = source
            .trim()
            .to_ascii_uppercase()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        parameters.push(format!("% {escaped} %"));
        filters.push(format!(
            "(' ' || f.sources || ' ') LIKE ?{} ESCAPE '\\'",
            parameters.len()
        ));
    }
    let join = if filters.is_empty() {
        String::new()
    } else {
        let covering = if args.source.is_some() {
            ""
        } else {
            "INDEXED BY fragment_order"
        };
        format!(" JOIN fragments f {covering} ON f.id={table}.rowid")
    };
    parameters.push(terms::compact_expression(expression, original, args.phrase));
    filters.push(format!("{table} MATCH ?{}", parameters.len()));
    let mut stmt = index.prepare(&format!(
        "SELECT {table}.rowid,{ranking} FROM {table}{join} WHERE {}{rowids}",
        filters.join(" AND ")
    ))?;
    let mut keys = index.prepare(
        "SELECT kind!='daily',CAST(report_key AS BLOB) FROM fragments INDEXED BY fragment_order WHERE id=?"
    )?;
    let mut rows = stmt.query(params_from_iter(&parameters))?;
    let limit = args.limit.clamp(1, 500) as usize;
    type Hit = (f64, bool, Reverse<Vec<u8>>, i64);
    let order = |a: &Hit, b: &Hit| a.partial_cmp(b).expect("SQLite returns NaN as NULL");
    let mut top = Vec::with_capacity(2 * limit);
    let mut cutoff = f64::INFINITY;
    let mut total = 0;
    while let Some(row) = rows.next()? {
        total += 1;
        let score = row.get_ref(1)?.as_f64()?;
        if score > cutoff {
            continue;
        }
        let id: i64 = row.get(0)?;
        let (period, key) = keys.query_row([id], |r| r.try_into())?;
        top.push((score, period, Reverse(key), id));
        if top.len() == 2 * limit {
            cutoff = top.select_nth_unstable_by(limit - 1, order).1 .0;
            top.truncate(limit);
        }
    }
    top.sort_unstable_by(order);
    Ok((
        total,
        top.into_iter().take(limit).map(|hit| hit.3).collect(),
    ))
}

impl Query {
    fn results(
        &mut self,
        index: &Connection,
        ids: &[i64],
        verify_page: bool,
    ) -> rusqlite::Result<Vec<Value>> {
        let literals = if self.phrase {
            ",(SELECT literals FROM phrase_content WHERE id=f.id)"
        } else {
            ""
        };
        let ownership = if verify_page {
            " JOIN indexed_reports r ON r.kind=f.kind AND r.report_key=f.report_key
              AND r.fragments=(SELECT count(*) FROM fragments x
                 WHERE x.kind=f.kind AND x.report_key=f.report_key)"
        } else {
            ""
        };
        let mut get = index.prepare(&format!(
            "SELECT f.kind,f.report_key,f.title,f.body,f.sources,f.location,page.key{literals}
             FROM json_each(?1) page CROSS JOIN fragments f ON f.id=page.value{ownership}"
        ))?;
        let mut rows = get.query([json!(ids).to_string()])?;
        let mut results = vec![Value::Null; ids.len()];
        for batch in ids.chunks(SNIPPET_BATCH) {
            let mut pending = 0;
            for _ in batch {
                let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
                let position = row.get::<_, u32>(6)? as usize;
                let hit = self.hit(row, position)?;
                pending += usize::from(hit["snippet"].is_null());
                results[position] = hit;
            }
            self.fill_snippets(&mut results, pending)?;
        }
        Ok(results)
    }

    fn hit(&mut self, row: &Row<'_>, position: usize) -> rusqlite::Result<Value> {
        let kind = row.get_ref(0)?.as_str()?;
        let key = row.get_ref(1)?.as_str()?;
        let encoded_title = row.get_ref(2)?.as_str()?;
        let encoded_body = row.get_ref(3)?.as_str()?;
        let title = terms::decode(encoded_title);
        let snippet = self.prepare_snippet(row, position, &title, encoded_title, encoded_body)?;
        let sources: Vec<_> = row.get_ref(4)?.as_str()?.split_whitespace().collect();
        let mut hit = json!({
            "kind": kind, "report_label": key, "report_date": (kind == "daily").then_some(key),
            "title": title, "snippet": snippet, "sources": sources
        });
        if let Some(location) = row.get_ref(5)?.as_str_or_null()? {
            hit["location"] = serde_json::from_str(location).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    5,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
        }
        Ok(hit)
    }
}

fn like_snippet(text: &str, query: &str) -> Option<String> {
    let start = if query.bytes().any(|b| b.is_ascii_alphabetic()) {
        text.as_bytes()
            .windows(query.len())
            .position(|part| part.eq_ignore_ascii_case(query.as_bytes()))
    } else {
        text.find(query)
    }?;
    let end = start + query.len();
    const CONTEXT: usize = 40;
    let left = if start <= 2 * CONTEXT {
        0
    } else {
        text[..start]
            .rmatch_indices(terms::BOUNDARY)
            .nth(CONTEXT - 1)
            .map_or(0, |(i, _)| i)
    };
    let right = if text.len() - end <= 2 * CONTEXT {
        text.len()
    } else {
        text[end..]
            .match_indices(terms::BOUNDARY)
            .nth(CONTEXT - 1)
            .map_or(text.len(), |(i, _)| end + i + 1)
    };
    Some(terms::decode(&format!(
        "{}{}[{}]{}{}",
        if left > 0 { "…" } else { "" },
        &text[left..start],
        &text[start..end],
        &text[end..right],
        if right < text.len() { "…" } else { "" },
    )))
}
