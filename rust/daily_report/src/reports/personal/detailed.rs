use super::{
    material::{range_label, MaterialRenderer, MaterialView},
    *,
};

impl PersonalReport {
    /// Freeze the attachment and size both Markdown files before changing this report.
    pub fn render_detailed_output(&mut self, template: &str) -> Result<String, ReportError> {
        if self.schema_version != 6 {
            return Err(invalid("详细日报需要格式 v6"));
        }
        self.validate_content()?;
        let env = crate::reports::environment();
        let template = compile_template(&env, template)?;
        let labels = material_labels(&self.sources);
        let cited: BTreeSet<_> = self
            .items
            .iter()
            .flat_map(|item| &item.source_ids)
            .collect();
        let mut order: Vec<_> = self.sources.iter().enumerate().collect();
        // Keep the first copy of shared text before any link to it, even after dropping a suffix.
        order.sort_by_key(|(index, source)| {
            let start = source.coverage_limits["personal"]["excerpt_start"]
                .as_u64()
                .or_else(|| {
                    self.evidence
                        .get(&source.source_id)?
                        .first()?
                        .ranges
                        .first()
                        .map(|r| r.start)
                });
            (
                !cited.contains(&source.source_id),
                &source.relative_path,
                start,
                *index,
            )
        });
        let mut attachment = self.detailed_frame(&template, &labels, true, "", &self.quality)?;
        let mut materials = MaterialRenderer::new(self, MaterialView::Detailed);
        let mut supplements = Vec::new();
        let mut section = None;
        let mut supplement_start = attachment.len();
        for (index, source) in order {
            let required = cited.contains(&source.source_id);
            if section != Some(required) {
                if !required {
                    supplement_start = attachment.len();
                }
                attachment.push('\n');
                attachment.push_str(&fragment(
                    &template,
                    context! { section => "heading", required },
                )?);
                section = Some(required);
            }
            if !required {
                supplements.push((attachment.len(), index));
            }
            attachment.push('\n');
            attachment.push_str(&materials.render(
                &template,
                source,
                &labels[source.source_id.as_str()],
            )?);
        }

        // The digest has fixed width. Measure the linked body before its attachment hash exists.
        let placeholder = format!("attachments/{}.{}.md", self.date, "0".repeat(64));
        let body_len = self
            .detailed_frame(&template, &labels, false, &placeholder, &self.quality)?
            .len();
        let mut reduction = None;
        if body_len + attachment.len() > MAX_REPORT_BYTES {
            let body_len = self
                .detailed_frame(&template, &labels, false, &placeholder, "partial")?
                .len();
            let available = MAX_REPORT_BYTES
                .checked_sub(body_len)
                .ok_or_else(too_large)?;
            let &(_, last) = supplements.last().ok_or_else(too_large)?;
            // Each offset is the start of a whole source. No re-render or re-hash per removal.
            for (kept, &(offset, first)) in supplements.iter().enumerate().rev() {
                let end = if kept == 0 { supplement_start } else { offset };
                if end >= available {
                    continue;
                }
                let count = supplements.len() - kept;
                let span = if first == last {
                    self.block_scope(first)
                } else {
                    format!("{} 至 {}", self.block_scope(first), self.block_scope(last))
                };
                let message =
                    format!("附件因字节上限省略了 {count} 块补充材料，按路径排列的范围为 {span}。");
                let mut note = format!("\n{}\n", crate::reports::markdown_inline(&message));
                if end + note.len() > available {
                    note = format!(
                        "\n省略补充材料 {count} 块（{} 至 {}，按路径排列）。\n",
                        source_label(first),
                        source_label(last)
                    );
                }
                if end + note.len() <= available {
                    attachment.truncate(end);
                    attachment.push_str(&note);
                    reduction = Some(CoverageGap::new(
                        ATTACHMENT_REDUCED,
                        "publish",
                        None,
                        &message,
                    ));
                    break;
                }
            }
            if reduction.is_none() {
                return Err(too_large());
            }
        }
        let attachment = EvidenceAttachment::new(attachment);
        let quality = if reduction.is_some() {
            "partial"
        } else {
            &self.quality
        };
        let link = attachment.link(&self.date);
        let body = self.detailed_frame(&template, &labels, false, &link, quality)?;
        if body.len() + attachment.markdown.len() > MAX_REPORT_BYTES {
            return Err(too_large());
        }
        validate_attachment_link(&body, &link)?;
        self.gaps.retain(|gap| gap.code != ATTACHMENT_REDUCED);
        if let Some(gap) = reduction {
            self.gaps.push(gap);
            self.quality = "partial".into();
        }
        self.evidence_attachment = Some(attachment);
        Ok(body)
    }

    fn block_scope(&self, index: usize) -> String {
        let source = &self.sources[index];
        let path = source.relative_path.as_deref().unwrap_or("用户补充");
        let mut ranges = self
            .evidence
            .get(&source.source_id)
            .into_iter()
            .flatten()
            .flat_map(|r| &r.ranges);
        let location = match (ranges.next(), ranges.next_back()) {
            (Some(first), Some(last)) if first != last => {
                format!(" · {} 至 {}", range_label(first), range_label(last))
            }
            (Some(first), _) => format!(" · {}", range_label(first)),
            _ => String::new(),
        };
        format!("{}（{path}{location}）", source_label(index))
    }

    pub(super) fn detailed_body(&self, template: &str, link: &str) -> Result<String, ReportError> {
        let env = crate::reports::environment();
        let template = compile_template(&env, template)?;
        self.detailed_frame(
            &template,
            &material_labels(&self.sources),
            false,
            link,
            &self.quality,
        )
    }

    fn detailed_frame(
        &self,
        template: &Template<'_, '_>,
        labels: &BTreeMap<String, String>,
        evidence_only: bool,
        link: &str,
        quality: &str,
    ) -> Result<String, ReportError> {
        let mut overview = Vec::new();
        let mut remaining = MAX_OVERVIEW_CHARS;
        if !evidence_only {
            for (index, item) in self.items.iter().enumerate() {
                let chars = item.title.chars().count();
                if chars <= remaining {
                    overview.push(json!({"number":index + 1, "title":item.title, "statement_kind":item.statement_kind}));
                    remaining -= chars;
                    if remaining == 0 || overview.len() == 3 {
                        break;
                    }
                }
            }
        }
        let mut gaps = BTreeMap::new();
        for gap in &self.gaps {
            if gap.code != ATTACHMENT_REDUCED {
                *gaps.entry(&gap.message).or_insert(0usize) += 1;
            }
        }
        fragment(
            template,
            crate::reports::template_value(&json!({
                "section":"report", "evidence_only":evidence_only, "evidence_link":link, "date":self.date,
                "selection":self.selection, "items":self.items, "overview":overview, "labels":labels, "quality":quality, "gaps":gaps,
            })),
        )
    }
}
