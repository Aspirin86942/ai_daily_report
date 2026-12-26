use super::{terms, types::Fragment};
use crate::reports::data::{EvidenceRef, RawContext, ReportSource};
use crate::reports::personal::material::{original_link, Caption, CaptionKind};
use crate::reports::personal::{material, source_label, PersonalReport};
use daily_parsers::contract::SourceRange;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const LEGACY_VERSION_PREFIX: &str = "文件版本：";

// Keep positions in the immutable, hash-verified publication. The report may also
// contain source blocks that were omitted from the published attachment.
#[derive(Default)]
struct Section<'a> {
    start: usize,
    anchor: Option<&'a str>,
    source: Option<usize>,
    caption: Option<Caption<'a>>,
    attribution: Option<Attribution<'a>>,
}

enum Attribution<'a> {
    Reference(&'a EvidenceRef),
    Context(RawContext<'a>),
}

fn anchor(line: &str) -> Option<&str> {
    let id = line.strip_prefix("<a id=\"")?.strip_suffix("\"></a>")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).then_some(id)
}

fn source_index(anchor: &str, report: &PersonalReport) -> Option<usize> {
    let label = anchor.split('-').next()?;
    let index = label
        .strip_prefix('s')?
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    (index < report.sources.len() && label == source_label(index).to_ascii_lowercase())
        .then_some(index)
}

fn followed_by_material(lines: &[&str]) -> bool {
    lines
        .iter()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| {
            anchor(line).is_some()
                || original_link(line).is_some()
                || line.starts_with(LEGACY_VERSION_PREFIX)
        })
}

fn html_text(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn verbatim_html_text(text: &str) -> String {
    // source_verbatim escapes `&` -> `&amp;` before turning real `\r` into `&#13;`.
    // Decode real CR entities first so literal `&#13;` (`&amp;#13;`) stays verbatim.
    html_text(&text.replace("&#13;\n", "\n").replace("&#13;", "\n"))
}

fn markdown_text(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek().is_some_and(|c| c.is_ascii_punctuation()) {
            output.push(chars.next().unwrap());
        } else {
            output.push(ch);
        }
    }
    html_text(&output)
}

fn visible_contexts(
    report: &PersonalReport,
    anchor_source: Option<usize>,
) -> impl Iterator<Item = RawContext<'_>> {
    // 仅来源锚点开启上下文序列。遇到第一个上下文标题时才为原文各行构建去重集合。
    anchor_source.into_iter().flat_map(move |index| {
        let source = &report.sources[index];
        let visible = material::context_visible(report.references(source));
        source
            .context_entries()
            .filter(move |entry| visible(entry.text))
    })
}

// v5 的上下文只作辅助定位。先逐项核验半开区间，避免倒序范围下溢，
// 也避免空行合并到相邻行后恰好与已发布的范围文字一致。
fn validated_ranges(value: &Value) -> Option<Vec<SourceRange>> {
    if value.is_null() {
        return Some(Vec::new());
    }
    let ranges = Vec::<SourceRange>::deserialize(value).ok()?;
    ranges
        .iter()
        .all(|r| r.validate().is_ok())
        .then_some(ranges)
}

pub(super) fn valid_location(encoded: &str) -> bool {
    serde_json::from_str::<Value>(encoded)
        .is_ok_and(|location| validated_ranges(&location["source_ranges"]).is_some())
}

fn context_literal<'a>(
    context: &RawContext<'_>,
    displayed: &'a str,
    range: Option<&str>,
    linked: bool,
) -> Option<(&'a str, Value)> {
    let ranges = validated_ranges(context.ranges)?;
    if !material::matches_published_ranges(&ranges, range.unwrap_or_default()) {
        return None;
    }
    let raw = crate::reports::normalize_newlines(context.text);
    let literal = if displayed == raw {
        displayed
    } else if linked && displayed.trim() == raw.trim() {
        displayed.trim()
    } else if linked {
        // A shared heading can point into a multi-line published quote. Only lend
        // the matching heading, never the rest of that other source's evidence.
        displayed
            .lines()
            .map(str::trim)
            .find(|line| *line == raw.trim())?
    } else {
        return None;
    };
    Some((literal, json!(ranges)))
}

pub(super) fn append(report: &PersonalReport, fragments: &mut Vec<Fragment>) {
    let Some(attachment) = &report.evidence_attachment else {
        return;
    };
    let path = attachment.link(&report.date);
    let lines: Vec<_> = attachment.markdown.lines().collect();
    let mut section = Section::default();
    let mut in_code = false;
    let mut next_reference = 0;
    let mut contexts = visible_contexts(report, None);
    let mut printed = BTreeMap::new();
    for (index, &line) in lines.iter().enumerate() {
        if in_code || line.starts_with("<pre><code>") {
            in_code = !line.ends_with("</code></pre>");
            continue;
        }
        let next = if let Some(id) = anchor(line) {
            let source = source_index(id, report);
            if source.is_some()
                && source == section.source
                && id.contains("-p")
                && section.caption.is_some()
            {
                section.anchor = Some(id);
                continue;
            }
            next_reference = 0;
            contexts = visible_contexts(report, source);
            Section {
                start: index,
                anchor: Some(id),
                source,
                ..Default::default()
            }
        } else if let Some((source, caption)) = section
            .source
            .zip(Caption::parse(line))
            .filter(|_| followed_by_material(&lines[index + 1..]))
        {
            // Only reference captions advance the source's evidence ordinal.
            let attribution = match caption.kind {
                CaptionKind::Reference => {
                    let refs = report.references(&report.sources[source]);
                    let reference = refs.get(next_reference);
                    next_reference += 1;
                    reference.map(Attribution::Reference)
                }
                CaptionKind::Context => contexts.next().map(Attribution::Context),
                CaptionKind::UserStatement => None,
            };
            // Repeated originals link to a previous part and have no part anchor of their own.
            Section {
                start: index,
                anchor: section.anchor.map(|a| a.split('-').next().unwrap_or(a)),
                source: Some(source),
                caption: Some(caption),
                attribution,
            }
        } else if line.starts_with("## ")
            || line.starts_with(material::OMISSION_PREFIX)
            || line.starts_with(material::SHORT_OMISSION_PREFIX)
        {
            Section {
                start: index,
                source: (line == "## 用户补充原文")
                    .then(|| {
                        report
                            .sources
                            .iter()
                            .position(|source| source.source_id == ReportSource::USER_ID)
                    })
                    .flatten(),
                ..Default::default()
            }
        } else {
            continue;
        };
        section.append(&lines[..index], report, &path, &mut printed, fragments);
        section = next;
    }
    section.append(&lines, report, &path, &mut printed, fragments);
}

impl Section<'_> {
    fn attributed_literal<'a>(
        &self,
        displayed: &'a str,
        range: Option<&str>,
        linked: bool,
    ) -> Option<(&'a str, Value)> {
        match self.attribution.as_ref()? {
            Attribution::Reference(r) => (crate::reports::normalize_newlines(&r.quote)
                == displayed)
                .then(|| (displayed, json!(r.ranges))),
            Attribution::Context(c) => context_literal(c, displayed, range, linked),
        }
    }

    fn legacy_ranges(&self, lines: &[&str], unit: Option<&str>) -> Option<Value> {
        let Attribution::Reference(r) = self.attribution.as_ref()? else {
            return None;
        };
        let hash_line = format!("内容指纹：\x60{}\x60", r.quote_sha256);
        (unit == Some(&crate::reports::evidence_text(&r.unit_id))
            && lines.contains(&hash_line.as_str()))
        .then(|| json!(r.ranges))
    }

    fn append(
        &self,
        lines: &[&str],
        report: &PersonalReport,
        path: &str,
        printed: &mut BTreeMap<String, String>,
        fragments: &mut Vec<Fragment>,
    ) {
        let slice = &lines[self.start..];
        let Some(last) = slice.iter().rposition(|line| !line.trim().is_empty()) else {
            return;
        };
        let slice = &slice[..=last];
        let text = slice
            .iter()
            .copied()
            .filter(|line| anchor(line).is_none())
            .collect::<Vec<_>>()
            .join("\n");
        if text.trim().is_empty() {
            return;
        }
        let detail = self.caption.as_ref().and_then(|caption| caption.detail);
        let mut range = detail.map(markdown_text);
        let mut source_ranges = None;
        let source = self.source.map(|i| &report.sources[i]);
        let literal_block = text.split_once("<pre><code>").and_then(|(before, rest)| {
            rest.rsplit_once("</code></pre>")
                .map(|(literal, after)| (before, literal, after))
        });
        let mut original = None;
        let mut literals = String::new();
        let body = if let Some((before, literal, after)) = literal_block {
            let literal = verbatim_html_text(literal);
            source_ranges = self
                .attributed_literal(&literal, range.as_deref(), false)
                .map(|(_, ranges)| ranges);
            let before = markdown_text(before);
            let after = markdown_text(after);
            for piece in [&before, &literal, &after] {
                terms::append_literal(&mut literals, piece);
            }
            let body = format!("{before}{literal}{after}");
            if let Some(id) = self.anchor {
                printed.insert(id.to_owned(), literal);
            }
            body
        } else if let Some((target, quote, ranges)) = slice
            .iter()
            .find_map(|line| original_link(line))
            .and_then(|id| {
                let (quote, ranges) =
                    self.attributed_literal(printed.get(id)?, range.as_deref(), true)?;
                Some((id, quote, ranges))
            })
        {
            source_ranges = Some(ranges);
            original = Some(format!("{path}#{target}"));
            let caption = markdown_text(&text);
            terms::append_literal(&mut literals, &caption);
            terms::append_literal(&mut literals, quote);
            format!("{caption}\n{quote}")
        } else {
            if report.schema_version == 5 {
                source_ranges = self.legacy_ranges(slice, detail);
                range = slice.iter().find_map(|line| {
                    line.strip_prefix(LEGACY_VERSION_PREFIX)?
                        .split_once("位置：")
                        .map(|(_, r)| markdown_text(r))
                });
            }
            let visible = markdown_text(&text);
            terms::append_literal(&mut literals, &visible);
            visible
        };
        let label = self.source.map(source_label).unwrap_or_default();
        let title = source.map_or_else(
            || "完整依据".to_owned(),
            |source| {
                format!(
                    "{label} · {}",
                    source.relative_path.as_deref().unwrap_or("用户补充原文")
                )
            },
        );
        let link = self
            .anchor
            .map_or_else(|| path.to_owned(), |a| format!("{path}#{a}"));
        terms::append_literal(&mut literals, &label);
        if let Some(path) = source.and_then(|s| s.relative_path.as_deref()) {
            terms::append_literal(&mut literals, path);
        }
        fragments.push(Fragment { title, body, sources: label, literals, location: Some(json!({
            "attachment":path, "anchor":self.anchor, "link":link,
            "line_start":self.start + 1, "line_end":self.start + slice.len(),
            "source_id":source.map(|s| &s.source_id), "relative_path":source.and_then(|s| s.relative_path.as_deref()),
            "range":range, "source_ranges":source_ranges, "original_link":original,
        })) });
    }
}
