use crate::types::Format;
use serde_json::Value;

pub fn render(value: &Value, format: Format) -> String {
    if matches!(format, Format::Json) {
        return serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    }
    let Some(results) = value.get("results") else {
        return format!(
            "索引重建完成：读取 {} 份报告，建立 {} 个片段，跳过 {} 份报告。",
            value["source_count"], value["indexed_fragments"], value["skipped_reports"]
        );
    };
    let mut output = Vec::new();
    for result in results.as_array().into_iter().flatten() {
        let kind = match result["kind"].as_str() {
            Some("daily") => "日报",
            Some("weekly") => "周报",
            Some("monthly") => "月报",
            _ => "报告",
        };
        let sources = result["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        let mut line = format!(
            "{} · {kind} · {}\n  {}\n  来源：{}",
            result["report_label"].as_str().unwrap_or(""),
            result["title"].as_str().unwrap_or(""),
            result["snippet"].as_str().unwrap_or(""),
            if sources.is_empty() { "无" } else { &sources },
        );
        if let Some(location) = result.get("location") {
            line.push_str(&format!(
                "\n  附件：{}（第 {}–{} 行）{}",
                location["link"].as_str().unwrap_or(""),
                location["line_start"],
                location["line_end"],
                location["range"]
                    .as_str()
                    .map(|r| format!(" · {r}"))
                    .unwrap_or_default()
            ));
            if let Some(original) = location["original_link"].as_str() {
                line.push_str(&format!("\n  原文：{original}"));
            }
        }
        output.push(line);
    }
    if output.is_empty() {
        "未找到匹配的报告片段。".into()
    } else {
        output.join("\n\n")
    }
}
