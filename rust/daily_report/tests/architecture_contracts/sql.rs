//! 仅识别已经约定的静态 SQLite 片段。保留字面量与标点，不执行 SQL。

fn quoted_len(sql: &str, open: u8) -> usize {
    let close = if open == b'[' { b']' } else { open };
    let mut offset = 1;
    while let Some(end) = sql[offset..].find(char::from(close)) {
        offset += end + 1;
        if open == b'[' || sql.as_bytes().get(offset) != Some(&close) {
            return offset;
        }
        // 单引号字符串和双引号、反引号标识符均可用双写保留内部引号。
        offset += 1;
    }
    sql.len()
}

fn tokens(mut sql: &str) -> Vec<&str> {
    let mut result = Vec::new();
    while !sql.is_empty() {
        if let Some(comment) = sql.strip_prefix("--") {
            sql = comment.split_once('\n').map_or("", |(_, rest)| rest);
            continue;
        }
        if let Some(comment) = sql.strip_prefix("/*") {
            sql = comment.split_once("*/").map_or("", |(_, rest)| rest);
            continue;
        }
        let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$') || !c.is_ascii();
        let size = match sql.as_bytes()[0] {
            open @ (b'\'' | b'"' | b'`' | b'[') => quoted_len(sql, open),
            b':' | b'@' => sql[1..]
                .find(|ch| !word(ch))
                .map_or(sql.len(), |end| end + 1),
            b if b.is_ascii_whitespace() => {
                sql = sql.trim_ascii_start();
                continue;
            }
            _ => sql.find(|ch| !word(ch)).unwrap_or(sql.len()).max(1),
        };
        let (token, rest) = sql.split_at(size);
        result.push(token);
        sql = rest;
    }
    result
}

fn identifier(token: &str) -> &str {
    match token.as_bytes() {
        [b'"', .., b'"'] | [b'`', .., b'`'] | [b'[', .., b']'] => &token[1..token.len() - 1],
        _ => token,
    }
}

pub(super) fn has_phase_set(sql: &str, sorted: &[&str]) -> bool {
    if !sql.contains("'prepared'") {
        return false;
    }
    let words = tokens(sql);
    words.windows(3).enumerate().any(|(i, prefix)| {
        if !identifier(prefix[0]).eq_ignore_ascii_case("phase")
            || !prefix[1].eq_ignore_ascii_case("in")
            || prefix[2] != "("
        {
            return false;
        }
        let mut phases = Vec::new();
        let mut values = words[i + 3..].iter();
        while let Some(&value) = values.next() {
            phases.push(value);
            match values.next() {
                Some(&",") => continue,
                Some(&")") => {
                    phases.sort_unstable();
                    return phases == sorted;
                }
                _ => return false,
            }
        }
        false
    })
}

pub(super) fn writes_indexed_reports(sql: &str) -> bool {
    let sql = sql.to_ascii_lowercase();
    sql.contains("indexed_reports") && writes_table(&tokens(&sql), "indexed_reports")
}

pub(super) fn upserts_metadata_values(sql: &str) -> bool {
    let sql = sql.to_ascii_lowercase();
    if !sql.contains("report_metadata") || !sql.contains("conflict") {
        return false;
    }
    // 只识别无条件写入键值的语句。模型自检从成功运行中选择，另有条件限制。
    tokens(&sql).split(|word| *word == ";").any(|statement| {
        writes_table(statement, "report_metadata")
            && statement.contains(&"values")
            && statement.windows(2).any(|pair| pair == ["on", "conflict"])
            && has_unconditional_update(statement)
    })
}

fn has_unconditional_update(statement: &[&str]) -> bool {
    let Some(start) = statement
        .windows(2)
        .position(|pair| pair == ["do", "update"])
    else {
        return false;
    };
    // VALUES 和 SET 的标量子查询也能带 WHERE，只有更新子句本身的条件限制覆盖。
    let mut depth = 0usize;
    for &word in &statement[start + 2..] {
        match word {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            "where" if depth == 0 => return false,
            _ => {}
        }
    }
    true
}

fn writes_table(words: &[&str], table: &str) -> bool {
    words.iter().enumerate().any(|(i, word)| {
        let before = match &words[..i] {
            [before @ .., _, "."] => before,
            before => before,
        };
        // SQLite 在表名位置也接受单引号，其他位置的单引号内容仍视作完整字面量。
        let target = word
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .unwrap_or_else(|| identifier(word));
        target == table
            && words.get(i + 1) != Some(&".")
            && matches!(
                before,
                [.., "into"] | [.., "update"] | [.., "update", "or", _] | [.., "delete", "from"]
            )
    })
}
