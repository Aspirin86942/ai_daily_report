use super::types::{group_index, invalid, source_label, EvidenceAttachment, PersonalReport};
use crate::{
    reports::template::{environment, template_value},
    ReportError,
};
use serde_json::json;

impl PersonalReport {
    /// Input v6 and v7 share report schema 6. This historical API renders the detailed
    /// layout; the frozen input selects the bounded layout explicitly for v7.
    pub fn render(&self, template: &str) -> Result<String, ReportError> {
        if self.schema_version == 6 {
            if let Some(attachment) = &self.evidence_attachment {
                let body = self.detailed_body(template, &attachment.link(&self.date))?;
                self.validate_output(&body)?;
                return Ok(body);
            }
            return self.clone().render_detailed_output(template);
        }
        let link = match &self.evidence_attachment {
            Some(attachment) => attachment.link(&self.date),
            None => self
                .render_attachment(template)?
                .map_or_else(String::new, |attachment| attachment.link(&self.date)),
        };
        self.render_view(template, false, &link)
    }

    /// Both views use the same frozen template. Old inline templates stay inline.
    pub fn render_attachment(
        &self,
        template: &str,
    ) -> Result<Option<EvidenceAttachment>, ReportError> {
        if self.schema_version == 6 {
            if let Some(attachment) = &self.evidence_attachment {
                self.validate()?;
                return Ok(Some(attachment.clone()));
            }
            let mut report = self.clone();
            report.render_detailed_output(template)?;
            return Ok(report.evidence_attachment);
        }
        if !template.starts_with("{% if evidence_only %}") {
            return Ok(None);
        }
        Ok(Some(EvidenceAttachment::new(
            self.render_view(template, true, "")?,
        )))
    }

    /// A no-save preview has no files to link to, so carry its evidence inline.
    pub fn render_preview(&self, template: &str) -> Result<String, ReportError> {
        let body = if self.schema_version == 6 {
            if self.evidence_attachment.is_none() {
                let mut report = self.clone();
                report.render_detailed_output(template)?;
                return report.render_preview(template);
            }
            self.validate()?;
            let body = self.detailed_body(template, "")?;
            self.validate_output_size((body.len() + 1) as u64)?;
            body
        } else {
            self.render_view(template, false, "")?
        };
        Ok(match &self.evidence_attachment {
            Some(attachment) => format!("{body}\n{}", attachment.markdown),
            None => body,
        })
    }

    fn render_view(
        &self,
        template: &str,
        evidence_only: bool,
        evidence_link: &str,
    ) -> Result<String, ReportError> {
        self.validate()?;
        let mut value = serde_json::to_value(self)?;
        value["evidence_only"] = json!(evidence_only);
        value["evidence_link"] = json!(evidence_link);
        let mut position = group_index();
        let mut gaps = Vec::new();
        for gap in &self.gaps {
            if let Some((_, count)) = gaps.get_mut(position(&gap.message)) {
                *count += 1;
            } else {
                gaps.push((&gap.message, 1usize));
            }
        }
        value["gaps_grouped"] = gaps
            .into_iter()
            .map(|(message, count)| json!({"message":message, "count":count}))
            .collect();
        value["sources_view"] = self
            .sources
            .iter()
            .enumerate()
            .map(|(index, source)| {
                json!({"id":source.source_id,"label":source_label(index),
                "path":source.relative_path.as_deref().unwrap_or("用户补充"),
                "observed":source.observed_at_utc,
                "refs":self.evidence.get(&source.source_id)})
            })
            .collect();
        let mut env = environment();
        env.add_template("personal", template)
            .map_err(|_| invalid("个人日报模板无效"))?;
        let body = env
            .get_template("personal")
            .and_then(|t| t.render(template_value(&value)))
            .map_err(|_| invalid("个人日报排版失败"))?;
        Ok(format!("{}\n", body.replace("\r\n", "\n").trim_end()))
    }
}
