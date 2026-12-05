use crate::{
    reports::period,
    search::{
        attachment, report_json, terms,
        types::{Fragment, MAX_FRAGMENT_CHARS},
    },
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn text_parts<'a>(value: &'a Value, parts: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => parts.push(text),
        Value::Array(items) => {
            for item in items {
                text_parts(item, parts);
            }
        }
        Value::Object(object) => {
            for field in [
                "title",
                "text",
                "background",
                "details",
                "detail",
                "status",
                "message",
            ] {
                if let Some(text) = object.get(field) {
                    text_parts(text, parts);
                }
            }
        }
        _ => {}
    }
}

fn bounded(text: &str) -> String {
    const MARKER: &str = "…[已截断]";
    if text.chars().count() <= MAX_FRAGMENT_CHARS {
        text.to_owned()
    } else {
        let prefix: String = text
            .chars()
            .take(MAX_FRAGMENT_CHARS - MARKER.chars().count())
            .collect();
        format!("{prefix}{MARKER}")
    }
}

fn source_ids<'a>(value: &'a Value, ids: &mut BTreeSet<&'a str>) {
    match value {
        Value::Array(items) => {
            for item in items {
                source_ids(item, ids);
            }
        }
        Value::Object(object) => {
            if let Some(items) = object.get("source_ids").and_then(Value::as_array) {
                ids.extend(items.iter().filter_map(Value::as_str));
            }
            for (key, item) in object {
                if key != "source_ids" {
                    source_ids(item, ids);
                }
            }
        }
        _ => {}
    }
}

struct ReportSources<'a> {
    paths: Vec<&'a str>,
    by_id: BTreeMap<&'a str, Vec<usize>>,
    detailed: bool,
}

impl<'a> ReportSources<'a> {
    fn new(report: &'a Value) -> Self {
        let mut paths = Vec::new();
        let mut by_id = BTreeMap::<_, Vec<_>>::new();
        for source in report["sources"].as_array().into_iter().flatten() {
            if let Some(id) = source["source_id"].as_str().or_else(|| source.as_str()) {
                by_id.entry(id).or_default().push(paths.len());
            }
            paths.push(source["relative_path"].as_str().unwrap_or(""));
        }
        Self {
            paths,
            by_id,
            detailed: report["schema_version"] == 6,
        }
    }

    fn positions(&self, item: &Value) -> Vec<usize> {
        let mut ids = BTreeSet::new();
        source_ids(item, &mut ids);
        if ids.is_empty() {
            return (0..self.paths.len()).collect();
        }
        let mut positions: Vec<_> = ids
            .into_iter()
            .filter_map(|id| self.by_id.get(id))
            .flatten()
            .copied()
            .collect();
        positions.sort_unstable();
        positions
    }

    fn add_fragment(&self, fragments: &mut Vec<Fragment>, item: &Value, title: &str) {
        let mut parts = Vec::new();
        text_parts(item, &mut parts);
        let mut body = parts
            .iter()
            .flat_map(|p| p.split_whitespace())
            .collect::<Vec<_>>()
            .join(" ");
        if body.is_empty() {
            return;
        }
        let mut labels = Vec::new();
        // Keep the display and ordinary BM25 corpus unchanged. A phrase is sourced
        // from one original string, never the spaces used to join fields for display.
        let mut literals = terms::encode(title);
        for part in parts {
            terms::append_literal(&mut literals, part);
        }
        let mut separator = " 来源：";
        for position in self.positions(item) {
            let label = format!("S{:03}", position + 1);
            let path = self.paths[position];
            terms::append_literal(&mut literals, &label);
            terms::append_literal(&mut literals, path);
            body.push_str(separator);
            separator = " ";
            body.push_str(&label);
            for word in path.split_whitespace() {
                body.push(' ');
                body.push_str(word);
            }
            labels.push(label);
        }
        fragments.push(Fragment {
            title: bounded(&title.split_whitespace().collect::<Vec<_>>().join(" ")),
            // Detailed reports can carry long, source-validated items. Their tail is searchable too.
            body: if self.detailed { body } else { bounded(&body) },
            sources: labels.join(" "),
            location: None,
            literals,
        });
    }

    fn extract_items(&self, result: &mut Vec<Fragment>, items: &Value, default_title: &str) {
        for item in items.as_array().into_iter().flatten() {
            let title = item["title"].as_str().unwrap_or(default_title);
            self.add_fragment(result, item, title);
        }
    }
}

pub(super) fn fragments(raw: &str, kind: &str, key: &str) -> Vec<Fragment> {
    report_json::read(raw, kind == "daily")
        .map(|report| split_fragments(&report, kind, key))
        .unwrap_or_default()
}

fn split_fragments(report: &Value, kind: &str, key: &str) -> Vec<Fragment> {
    let sources = ReportSources::new(report);
    let mut result = Vec::new();
    if kind != "daily" {
        if let Ok(fields) = period::fields(kind) {
            for &(field, title) in fields {
                if let Some(title) = title {
                    sources.add_fragment(&mut result, &report[field], title);
                }
            }
        }
    } else if matches!(report["schema_version"].as_u64(), Some(5 | 6)) {
        if let Some(personal) = report_json::validated_personal(report) {
            sources.extract_items(&mut result, &report["items"], "事项");
            if result.is_empty() {
                sources.add_fragment(&mut result, &report["user_notes"], "用户补充");
                sources.add_fragment(&mut result, &report["gaps"], "材料范围");
            }
            if personal.date == key {
                attachment::append(&personal, &mut result);
            }
        }
    } else {
        let content = report.get("content").filter(|value| value.is_object());
        let body = content.unwrap_or(report);
        for (field, title) in [
            ("overview", "概览"),
            ("matters", "事项"),
            ("pending", "待确认"),
            ("summary_items", "概览"),
            ("verification_items", "待确认"),
        ] {
            sources.extract_items(&mut result, &body[field], title);
        }
        if content.is_none() {
            for (field, title) in [
                ("completed_work", "完成工作"),
                ("work_summary", "工作总结"),
                ("next_plan", "下步计划"),
            ] {
                sources.add_fragment(&mut result, &report[field], title);
            }
        }
    }
    result
}
