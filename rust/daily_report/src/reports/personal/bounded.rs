use super::material::{MaterialRenderer, MaterialView};
use super::types::{
    compile_template, fragment, invalid, literal_search, material_labels, too_large,
    validate_attachment_link, EvidenceAttachment, PersonalItem, PersonalReport, MAX_REPORT_BYTES,
};
use crate::{reports::template, ReportError};
use minijinja::{context, Template, Value};
use serde_json::json;
use std::collections::BTreeMap;

/// 同一稿件反复试排时复用模板和完整引用表，选材方只需要最终正文的 Unicode 字符数。
pub(crate) fn body_measure<'a>(
    template: &'a str,
    labels: &BTreeMap<String, String>,
    link: &'a str,
) -> Result<impl Fn(&[PersonalItem]) -> Result<usize, ReportError> + 'a, ReportError> {
    let template = compile_template(template)?;
    let labels = Value::from_pairs(labels.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    Ok(move |items: &[PersonalItem]| {
        bounded_body(&template, items, &labels, link, false).map(|body| body.chars().count())
    })
}

fn bounded_body(
    template: &Template<'_, '_>,
    items: &[PersonalItem],
    labels: &Value,
    link: &str,
    no_changes: bool,
) -> Result<String, ReportError> {
    let body = fragment(
        template,
        context! { section => "body", items => template::template_value(&json!(items)),
        labels, evidence_link => link, no_changes },
    )?;
    let complete = {
        let mut printed = literal_search(&body);
        items.iter().all(|item| {
            printed(&template::markdown_inline(&item.title))
                && printed(&template::markdown_lines(&item.text))
                && item.source_ids.iter().all(|id| {
                    labels.get_attr(id).is_ok_and(|value| {
                        value.as_str().is_some_and(|label| {
                            printed(&format!("[{label}]({link}#{})", label.to_ascii_lowercase()))
                        })
                    })
                })
        })
    };
    if body.trim().is_empty() || !complete {
        return Err(invalid("正文模板缺少完整事项或依据引用"));
    }
    Ok(body)
}

impl PersonalReport {
    pub(crate) fn prepare_bounded_attachment(
        &self,
        body_limit: usize,
        template: &str,
        frozen_link: Option<&str>,
    ) -> Result<EvidenceAttachment, ReportError> {
        self.validate_content()?;
        let current = self.render_bounded_attachment(body_limit, template, true);
        let Some(expected) = frozen_link else {
            return current;
        };
        if current
            .as_ref()
            .is_ok_and(|attachment| attachment.link(&self.date) == expected)
        {
            return current;
        }
        let historical = self.render_bounded_attachment(body_limit, template, false)?;
        if historical.link(&self.date) != expected {
            return Err(ReportError::new(
                "SNAPSHOT_CONTEXT_MISMATCH",
                "冻结计划与完整依据指纹不一致",
            ));
        }
        Ok(historical)
    }

    fn render_bounded_attachment(
        &self,
        body_limit: usize,
        template: &str,
        exact_columns: bool,
    ) -> Result<EvidenceAttachment, ReportError> {
        let render = compile_template(template)?;
        let mut markdown = fragment(
            &render,
            template::template_value(&json!({
                "section":"evidence", "date": self.date, "selection":self.selection, "gaps":self.gaps,
            })),
        )?;
        if !markdown
            .lines()
            .any(|line| line == "<a id=\"personal-evidence\"></a>")
        {
            return Err(invalid("依据模板缺少附件入口锚点"));
        }
        // UTF-8 uses up to four bytes per Unicode scalar in the final body.
        check_attachment_budget(body_limit, markdown.len(), 0)?;
        let labels = material_labels(&self.sources);
        let mut materials = MaterialRenderer::new(
            self,
            MaterialView::Bounded {
                template,
                exact_columns,
            },
        );
        for source in &self.sources {
            let block = materials.render(&render, source, &labels[&source.source_id])?;
            check_attachment_budget(body_limit, markdown.len() + 1 + block.len(), 0).map_err(
                |_| {
                    ReportError::new(
                        "PERSONAL_REPORT_TOO_LARGE",
                        format!(
                            "计入正文预留后超过 {MAX_REPORT_BYTES} 字节，超限材料为 {}（{}）",
                            source.relative_path.as_deref().unwrap_or("用户补充"),
                            labels[&source.source_id]
                        ),
                    )
                },
            )?;
            markdown.push('\n');
            markdown.push_str(&block);
        }
        let attachment = EvidenceAttachment::new(markdown);
        let (header, entry) = self.bounded_wrappers(&render, &attachment.link(&self.date))?;
        check_attachment_budget(
            body_limit,
            attachment.markdown.len(),
            header.len() + entry.len(),
        )?;
        attachment.validate()?;
        Ok(attachment)
    }

    pub(crate) fn render_bounded_output(
        &self,
        template: &str,
        preview: bool,
        body_limit: usize,
    ) -> Result<String, ReportError> {
        let attachment = self
            .evidence_attachment
            .as_ref()
            .ok_or_else(|| invalid("缺少完整依据附件"))?;
        let link = if preview {
            String::new()
        } else {
            attachment.link(&self.date)
        };
        let render = compile_template(template)?;
        let (header, entry) =
            self.bounded_wrappers(&render, if preview { "#personal-evidence" } else { &link })?;
        let body = bounded_body(
            &render,
            &self.items,
            &Value::from_pairs(material_labels(&self.sources)),
            &link,
            self.quality == "no_changes",
        )?;
        if body.chars().count() > body_limit {
            return Err(ReportError::new(
                "PERSONAL_REPORT_BODY_TOO_LONG",
                format!("正文超过 {body_limit} 个 Unicode 字符"),
            ));
        }
        let mut output = format!("{header}\n{body}\n{entry}");
        if preview {
            self.validate_output_size((output.len() + 1) as u64)?;
            output.push('\n');
            output.push_str(&attachment.markdown);
        } else {
            self.validate_output(&output)?;
        }
        Ok(output)
    }

    fn bounded_wrappers(
        &self,
        template: &Template<'_, '_>,
        link: &str,
    ) -> Result<(String, String), ReportError> {
        let header = fragment(
            template,
            context! { section => "header", date => &self.date },
        )?;
        let entry = fragment(
            template,
            context! { section => "entry", evidence_link => link },
        )?;
        validate_attachment_link(&entry, link)?;
        Ok((header, entry))
    }
}

fn check_attachment_budget(
    body_limit: usize,
    attachment: usize,
    wrappers: usize,
) -> Result<(), ReportError> {
    if attachment + wrappers + 2 + 4 * body_limit > MAX_REPORT_BYTES {
        return Err(too_large());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::check_attachment_budget;
    use crate::reports::personal::{
        material::{compact_ranges_label, matches_published_ranges},
        Material, PersonalReport, Selection, DETAILED_SCAN_TEMPLATE, MAX_BODY_CHARS,
        MAX_REPORT_BYTES, SCAN_TEMPLATE_V7,
    };
    use crate::{
        infra::json::digest,
        reports::data::{EvidenceRef, ReportSource},
        types::{new_run_id, parse_date, RunContext},
    };
    use chrono::Utc;
    use daily_parsers::contract::{SourceRange, SourceRangeUnit};
    use serde_json::json;

    fn col_range(row: u64, col_start: u64, col_end: u64) -> SourceRange {
        let mut range =
            SourceRange::new(SourceRangeUnit::SheetRow, row, row + 1, Some("汇总".into()));
        range.column_start = Some(col_start);
        range.column_end = Some(col_end);
        range
    }

    fn test_selection(block_count: usize, omitted_rows: u64) -> (RunContext, Selection, String) {
        let context = RunContext::new(
            new_run_id(),
            "2026-11-26T01:00:00Z"
                .parse::<chrono::DateTime<Utc>>()
                .unwrap(),
            parse_date("2026-11-25").unwrap(),
            "isolated".into(),
        )
        .unwrap();
        let header = format!(
            "A1=员工编号 | B1=姓名 | C1=部门 | D1=备注_{}",
            "长表头字段".repeat(65)
        );
        let raw_hash = digest(b"workbook-bytes");
        let ctx_ranges = vec![col_range(1, 1, 4), col_range(1, 4, 6), col_range(1, 8, 9)];
        let mut materials = Vec::with_capacity(block_count);
        for index in 0..block_count {
            let row = (index + 2) as u64;
            let text = format!("A{row}={index} | B{row}=员工{index} | C{row}=生产部");
            let mut source = ReportSource::user(&text, context.started_at);
            source.source_kind = "file".into();
            source.source_id = format!("src_{}", digest(format!("block-{index}").as_bytes()));
            source.relative_path = Some("2026年/测试多块工作簿.xlsx".into());
            source.extension = Some(".xlsx".into());
            source.content_sha256 = Some(raw_hash.clone());
            source.coverage_limits["personal"] =
                json!({"context":[{"text":header, "ranges":ctx_ranges}]});
            if index == 0 && omitted_rows > 0 {
                let omitted: Vec<_> = (0..omitted_rows)
                    .map(|offset| col_range(50 + offset, 1 + (offset % 3), 8 + (offset % 4)))
                    .collect();
                source.parse_truncated = true;
                source.coverage_limits["evidence_audit"]["omitted_ranges"] = json!(omitted);
            }
            let evidence = vec![EvidenceRef {
                source_id: source.source_id.clone(),
                version_id: format!("scan-content:{raw_hash}"),
                extraction_id: "scan:test".into(),
                unit_id: format!("e{index}"),
                side: "current".into(),
                raw_sha256: raw_hash.clone(),
                unit_sha256: source.excerpt_sha256.clone(),
                quote_sha256: source.excerpt_sha256.clone(),
                quote: text.clone(),
                unit_char_start: 0,
                input_start: 0,
                input_end: text.chars().count(),
                ranges: vec![col_range(row, 1, 4), col_range(row, 4, 6)],
            }];
            materials.push(Material {
                source,
                text,
                evidence,
                priority: 1,
            });
        }
        let mut selection = Selection::from_user_note(String::new(), context.started_at);
        selection.summary.observed_files = 1;
        selection.summary.inspected_files = 1;
        selection.summary.selected_files = 1;
        selection.summary.selected_chars = materials.iter().map(|m| m.source.excerpt_chars).sum();
        selection.materials = materials;
        selection.validate().unwrap();
        (context, selection, header)
    }

    fn test_report(block_count: usize, omitted_rows: u64) -> (PersonalReport, String) {
        let (context, selection, header) = test_selection(block_count, omitted_rows);
        let frozen = json!(selection);
        assert_eq!(frozen["summary"].as_object().unwrap().len(), 7);
        let selection: Selection = serde_json::from_value(frozen.clone()).unwrap();
        assert_eq!(json!(selection), frozen);
        (
            PersonalReport::from_selection(&context, "work", &selection),
            header,
        )
    }

    #[test]
    fn fresh_omissions_never_cover_unrelated_columns_after_freezing() {
        let (ctx, mut fresh, _) = test_selection(1, 0);
        let whole_row = SourceRange::new(SourceRangeUnit::SheetRow, 11, 12, Some("汇总".into()));
        fresh.materials[0].source.coverage_limits["evidence_audit"]["omitted_ranges"] = json!([
            col_range(9, 5, 8),
            col_range(8, 2, 4),
            col_range(10, 5, 8),
            col_range(8, 7, 8),
            whole_row
        ]);
        let frozen = json!(fresh);
        let restored: Selection = serde_json::from_value(frozen.clone()).unwrap();
        assert_eq!(json!(restored), frozen);
        let report = PersonalReport::from_selection(&ctx, "work", &restored);
        let text = report
            .prepare_bounded_attachment(MAX_BODY_CHARS, SCAN_TEMPLATE_V7, None)
            .unwrap()
            .markdown;
        assert!(text.contains("第 8 行，第 2–3 列"));
        assert!(text.contains("第 8 行，第 7 列"));
        assert!(text.contains("第 9–10 行，第 5–7 列"));
        assert!(text.contains("汇总 · 第 11 行\n"));
        assert!(!text.contains("第 8–10 行"));
    }

    #[test]
    fn shared_material_keeps_both_attachment_formats_byte_stable() {
        let (mut report, _) = test_report(3, 2);
        report.schema_version = 6;
        let historical = format!(
            "attachments/{}.df0fad3fae54d1a5ee7453d7f82042c4418d76aa4e283bbeab73133ffc456f6d.md",
            report.date
        );
        let bounded = report
            .prepare_bounded_attachment(MAX_BODY_CHARS, SCAN_TEMPLATE_V7, Some(&historical))
            .unwrap();
        let current = report
            .prepare_bounded_attachment(MAX_BODY_CHARS, SCAN_TEMPLATE_V7, None)
            .unwrap();
        assert_ne!(bounded.sha256, current.sha256);
        assert_eq!(
            report
                .prepare_bounded_attachment(
                    MAX_BODY_CHARS,
                    SCAN_TEMPLATE_V7,
                    Some(&current.link(&report.date))
                )
                .unwrap()
                .markdown,
            current.markdown
        );
        assert_eq!(
            report
                .prepare_bounded_attachment(
                    MAX_BODY_CHARS,
                    SCAN_TEMPLATE_V7,
                    Some(&super::EvidenceAttachment::placeholder_link(&report.date))
                )
                .unwrap_err()
                .code,
            "SNAPSHOT_CONTEXT_MISMATCH"
        );
        report
            .render_detailed_output(DETAILED_SCAN_TEMPLATE)
            .unwrap();
        let detailed = report.evidence_attachment.unwrap();
        assert_eq!(
            detailed.sha256,
            "e40f5c7d36015f270e6f1142ec53330b3c509103fcfc87ed54400adef1ef4dd9"
        );
        assert_eq!(
            bounded.sha256,
            "df0fad3fae54d1a5ee7453d7f82042c4418d76aa4e283bbeab73133ffc456f6d"
        );
    }

    #[test]
    fn historical_custom_template_may_only_render_the_frozen_range_count() {
        let (report, _) = test_report(3, 2);
        let template = format!("{{% if section != 'material' or omitted|length <= 1 %}}{SCAN_TEMPLATE_V7}{{% endif %}}");
        let old = report
            .render_bounded_attachment(MAX_BODY_CHARS, &template, false)
            .unwrap();
        assert!(report
            .prepare_bounded_attachment(MAX_BODY_CHARS, &template, None)
            .is_err());
        let restored = report
            .prepare_bounded_attachment(MAX_BODY_CHARS, &template, Some(&old.link(&report.date)))
            .unwrap();
        assert_eq!(old.markdown, restored.markdown);
        let wrong = super::EvidenceAttachment::placeholder_link(&report.date);
        assert_eq!(
            report
                .prepare_bounded_attachment(MAX_BODY_CHARS, &template, Some(&wrong))
                .unwrap_err()
                .code,
            "SNAPSHOT_CONTEXT_MISMATCH"
        );
    }

    #[test]
    fn attachment_budget_reserves_maximum_utf8_body_and_exact_wrapper_bytes() {
        assert_eq!(MAX_REPORT_BYTES, 10_000_000);
        let wrappers = 104;
        let remaining = MAX_REPORT_BYTES - wrappers - 2 - 4 * MAX_BODY_CHARS;
        assert!(check_attachment_budget(MAX_BODY_CHARS, remaining, wrappers).is_ok());
        assert_eq!(
            check_attachment_budget(MAX_BODY_CHARS, remaining + 1, wrappers)
                .unwrap_err()
                .code,
            "PERSONAL_REPORT_TOO_LARGE"
        );
    }

    #[test]
    fn bounded_attachment_deduplicates_repeated_context_and_coalesces_omitted_ranges() {
        let (report, header) = test_report(300, 500);
        let attachment = report
            .render_bounded_attachment(MAX_BODY_CHARS, SCAN_TEMPLATE_V7, false)
            .unwrap();
        assert!(attachment.markdown.len() < MAX_REPORT_BYTES);
        let full_header = format!(
            "<pre><code>{}</code></pre>",
            crate::reports::template::source_verbatim(&header)
        );
        assert_eq!(attachment.markdown.matches(&full_header).count(), 1);
        assert_eq!(
            attachment
                .markdown
                .matches("[查看相同原文](#s001-p1)")
                .count(),
            299
        );
        assert!(attachment.markdown.contains("汇总 · 第 1 行，第 1–5、8 列"));
        assert_eq!(
            attachment
                .markdown
                .matches("解析或摘录上限导致未覆盖")
                .count(),
            1
        );
        assert!(attachment
            .markdown
            .contains("解析或摘录上限导致未覆盖 · 汇总 · 第 50–549 行，第 1–10 列"));

        // Older frozen templates without `part.previous` keep inline rendering.
        let (small, _) = test_report(2, 0);
        let legacy_template = SCAN_TEMPLATE_V7.replace("\r\n", "\n").replace(
            "{% if part.previous %}[查看相同原文](#{{ part.previous }})\n{% else %}<a id=\"{{ part.anchor }}\"></a>\n<pre><code>{{ part.text | source_verbatim }}</code></pre>\n{% endif %}",
            "<a id=\"{{ part.anchor }}\"></a>\n<pre><code>{{ part.text | source_verbatim }}</code></pre>\n",
        );
        let legacy = small
            .prepare_bounded_attachment(MAX_BODY_CHARS, &legacy_template, None)
            .unwrap();
        assert_eq!(legacy.markdown.matches(&full_header).count(), 2);
        assert!(!legacy.markdown.contains("[查看相同原文]"));
    }

    #[test]
    fn compact_ranges_preserves_reverse_disjoint_and_merges_reverse_overlapping() {
        let range = |start, end| SourceRange {
            unit: SourceRangeUnit::SheetRow,
            label: Some("汇总".into()),
            start,
            end,
            column_start: Some(1),
            column_end: Some(4),
        };
        assert_eq!(
            compact_ranges_label(&[range(16, 17), range(4, 5)]),
            "汇总 · 第 16 行，第 1–3 列、汇总 · 第 4 行，第 1–3 列"
        );
        assert_eq!(
            compact_ranges_label(&[range(10, 15), range(8, 12)]),
            "汇总 · 第 8–14 行，第 1–3 列"
        );
        assert_eq!(
            compact_ranges_label(&[range(1, 3), range(3, 5)]),
            "汇总 · 第 1–4 行，第 1–3 列"
        );
    }

    #[test]
    fn published_ranges_accept_both_layouts_with_one_space_per_line_break_character() {
        let mut first = col_range(9, 1, 3);
        first.label = Some("汇\r\n总".into());
        let mut last = col_range(9, 3, 6);
        last.label = Some("汇  总".into());
        let ranges = [first, last];
        assert!(matches_published_ranges(
            &ranges,
            "汇  总 · 第 9 行，第 1–2 列、汇  总 · 第 9 行，第 3–5 列"
        ));
        assert!(matches_published_ranges(
            &ranges,
            "汇  总 · 第 9 行，第 1–5 列"
        ));
        assert!(!matches_published_ranges(
            &ranges,
            "汇 总 · 第 9 行，第 1–5 列"
        ));
        assert!(matches_published_ranges(&[], ""));
        assert!(!matches_published_ranges(&[], "第 1 行"));
    }

    #[test]
    fn range_groups_keep_first_order_normalized_labels_and_distinct_units() {
        let mut first = col_range(9, 5, 8);
        first.label = Some("汇\r\n总".into());
        let mut more = col_range(9, 1, 6);
        more.label = Some("汇  总".into());
        let mut table = more.clone();
        table.unit = SourceRangeUnit::TableRow;
        assert_eq!(
            compact_ranges_label(&[first, col_range(1, 7, 9), table, more]),
            "汇  总 · 第 9 行，第 1–7 列、汇总 · 第 1 行，第 7–8 列、汇  总 · 第 9 行，第 1–5 列"
        );
        let overlap: Vec<_> = (1..=4096).rev().map(|row| col_range(row, 1, 6)).collect();
        assert_eq!(
            compact_ranges_label(&overlap),
            "汇总 · 第 1–4096 行，第 1–5 列"
        );
    }

    #[test]
    fn frozen_templates_can_reorder_or_reuse_literals_but_must_print_every_link() {
        use crate::reports::personal::{
            compile_template, material_labels, ItemKind, PersonalItem, StatementKind,
        };
        let (report, _) = test_report(2, 0);
        let labels = minijinja::Value::from_pairs(material_labels(&report.sources));
        let item = PersonalItem {
            title: "标题".into(),
            text: "金额 < 8".into(),
            kind: ItemKind::Progress,
            statement_kind: StatementKind::Observed,
            source_ids: report.sources.iter().map(|s| s.source_id.clone()).collect(),
        };
        let render = |text: &str| {
            super::bounded_body(
                &compile_template(text).unwrap(),
                &[item.clone(), item.clone()],
                &labels,
                "e",
                false,
            )
        };
        let body = "[S002](e#s002) 金额 &lt; 8 [S001](e#s001) 标题";
        assert_eq!(render(body).unwrap(), format!("{body}\n"));
        for needle in ["[S002](e#s002)", "金额 &lt; 8", "标题"] {
            assert_eq!(
                render(&body.replace(needle, "")).unwrap_err().code,
                "PERSONAL_REPORT_INVALID"
            );
        }
    }

    #[test]
    fn omissions_and_historical_gap_messages_keep_first_seen_order() {
        use crate::reports::data::CoverageGap;
        let (mut report, _) = test_report(1, 0);
        let mut a = col_range(9, 5, 8);
        a.label = Some("甲".into());
        let mut b = col_range(3, 2, 4);
        b.label = Some("乙".into());
        let mut c = col_range(8, 2, 4);
        c.label = Some("甲".into());
        report.sources[0].coverage_limits["evidence_audit"]["omitted_ranges"] = json!([a, b, c]);
        let attachment = report
            .render_bounded_attachment(MAX_BODY_CHARS, SCAN_TEMPLATE_V7, false)
            .unwrap();
        assert!(
            attachment
                .markdown
                .find("甲 · 第 8–9 行，第 2–7 列")
                .unwrap()
                < attachment.markdown.find("乙 · 第 3 行，第 2–3 列").unwrap()
        );
        report.gaps = ["乙", "甲", "乙", "丙", "甲"]
            .iter()
            .map(|s| CoverageGap::new("gap", "scan", None, s))
            .collect();
        let body = report
            .render("{% for g in gaps_grouped %}{{ g.message }}{{ g.count }}{% endfor %}")
            .unwrap();
        assert_eq!(body, "乙2甲2丙1\n");
        report.sources[0].coverage_limits["evidence_audit"]["omitted_ranges"][1]["start"] =
            json!(0);
        assert_eq!(
            report
                .prepare_bounded_attachment(MAX_BODY_CHARS, SCAN_TEMPLATE_V7, None)
                .unwrap_err()
                .message,
            "未覆盖范围位置无效"
        );
    }
}
