use super::material::{
    range_label, MaterialRenderer, MaterialView, OMISSION_PREFIX, SHORT_OMISSION_PREFIX,
};
use super::types::{
    cited_ids, compile_template, fragment, invalid, material_labels, source_label, too_large,
    validate_attachment_link, EvidenceAttachment, PersonalReport, ATTACHMENT_REDUCED,
    HISTORICAL_REPORT_BYTES, MAX_OVERVIEW_CHARS,
};
use crate::{
    reports::{
        data::{CoverageGap, ReportSource},
        template,
    },
    ReportError,
};
use minijinja::{context, Template};
use serde_json::json;
use std::collections::BTreeMap;

struct DetailedAttachment {
    markdown: String,
    supplements: Vec<(usize, usize)>,
}

impl PersonalReport {
    /// Freeze the attachment and size both Markdown files before changing this report.
    pub fn render_detailed_output(&mut self, template: &str) -> Result<String, ReportError> {
        if self.schema_version != 6 {
            return Err(invalid("详细日报需要格式 v6"));
        }
        self.validate_content()?;
        let env = template::environment();
        let template = compile_template(&env, template)?;
        let labels = material_labels(&self.sources);
        let mut attachment = self.render_detailed_attachment(&template, &labels)?;
        let reduction = self.reduce_supplements_to_budget(&template, &labels, &mut attachment)?;
        let attachment = EvidenceAttachment::new(attachment.markdown);
        let quality = if reduction.is_some() {
            "partial"
        } else {
            &self.quality
        };
        let link = attachment.link(&self.date);
        let body = self.detailed_frame(&template, &labels, false, &link, quality)?;
        if body.len() + attachment.markdown.len() > HISTORICAL_REPORT_BYTES {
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

    fn ordered_sources(&self) -> Vec<(usize, &ReportSource, bool)> {
        let cited = cited_ids(&self.items);
        let mut order: Vec<_> = self
            .sources
            .iter()
            .enumerate()
            .map(|(i, s)| (i, s, cited.contains(s.source_id.as_str())))
            .collect();
        // Keep the first copy of shared text before any link to it, even after dropping a suffix.
        order.sort_by_key(|(index, source, required)| {
            let start = source.coverage_limits["personal"]["excerpt_start"]
                .as_u64()
                .or_else(|| Some(self.references(source).first()?.ranges.first()?.start));
            (!*required, &source.relative_path, start, *index)
        });
        order
    }

    fn render_detailed_attachment(
        &self,
        template: &Template<'_, '_>,
        labels: &BTreeMap<String, String>,
    ) -> Result<DetailedAttachment, ReportError> {
        let mut attachment = self.detailed_frame(template, labels, true, "", &self.quality)?;
        let mut materials = MaterialRenderer::new(self, MaterialView::Detailed);
        let mut supplements = Vec::new();
        let mut section = None;
        for (index, source, required) in self.ordered_sources() {
            // Dropping the first supplement must also drop its section heading.
            if !required {
                supplements.push((attachment.len(), index));
            }
            if section != Some(required) {
                attachment.push('\n');
                attachment.push_str(&fragment(
                    template,
                    context! { section => "heading", required },
                )?);
                section = Some(required);
            }
            attachment.push('\n');
            attachment.push_str(&materials.render(
                template,
                source,
                &labels[source.source_id.as_str()],
            )?);
        }

        Ok(DetailedAttachment {
            markdown: attachment,
            supplements,
        })
    }

    fn reduce_supplements_to_budget(
        &self,
        template: &Template<'_, '_>,
        labels: &BTreeMap<String, String>,
        attachment: &mut DetailedAttachment,
    ) -> Result<Option<CoverageGap>, ReportError> {
        // The digest has fixed width. Measure the linked body before its attachment hash exists.
        let placeholder = EvidenceAttachment::placeholder_link(&self.date);
        let body_len = self
            .detailed_frame(template, labels, false, &placeholder, &self.quality)?
            .len();
        if body_len + attachment.markdown.len() <= HISTORICAL_REPORT_BYTES {
            return Ok(None);
        }
        let body_len = self
            .detailed_frame(template, labels, false, &placeholder, "partial")?
            .len();
        let available = HISTORICAL_REPORT_BYTES
            .checked_sub(body_len)
            .ok_or_else(too_large)?;
        let &(_, last) = attachment.supplements.last().ok_or_else(too_large)?;
        // Each offset is the start of a whole source. No re-render or re-hash per removal.
        for (kept, &(end, first)) in attachment.supplements.iter().enumerate().rev() {
            if end >= available {
                continue;
            }
            let count = attachment.supplements.len() - kept;
            let span = if first == last {
                self.block_scope(first)
            } else {
                format!("{} 至 {}", self.block_scope(first), self.block_scope(last))
            };
            let message =
                format!("{OMISSION_PREFIX} {count} 块补充材料，按路径排列的范围为 {span}。");
            let mut note = format!("\n{}\n", template::markdown_inline(&message));
            if end + note.len() > available {
                note = format!(
                    "\n{SHORT_OMISSION_PREFIX}{count} 块（{} 至 {}，按路径排列）。\n",
                    source_label(first),
                    source_label(last)
                );
            }
            if end + note.len() <= available {
                attachment.markdown.truncate(end);
                attachment.markdown.push_str(&note);
                return Ok(Some(CoverageGap::new(
                    ATTACHMENT_REDUCED,
                    "publish",
                    None,
                    &message,
                )));
            }
        }
        Err(too_large())
    }

    fn block_scope(&self, index: usize) -> String {
        let source = &self.sources[index];
        let path = source.relative_path.as_deref().unwrap_or("用户补充");
        let mut ranges = self.references(source).iter().flat_map(|r| &r.ranges);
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
        let env = template::environment();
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
            template::template_value(&json!({
                "section":"report", "evidence_only":evidence_only, "evidence_link":link, "date":self.date,
                "selection":self.selection, "items":self.items, "overview":overview, "labels":labels, "quality":quality, "gaps":gaps,
            })),
        )
    }
}
