use crate::{
    model::{personal as model, plan::PlannedStep},
    reports::{
        data::CoverageGap,
        personal::{PersonalReport, Selection, HISTORICAL_REPORT_BYTES},
    },
    ReportError,
};

pub(super) fn render_legacy_output(
    report: &mut PersonalReport,
    template: &str,
    selection: &Selection,
    plan: Option<&PlannedStep>,
) -> Result<String, ReportError> {
    let priorities = model::source_priorities(selection);
    loop {
        report.evidence_attachment = None;
        report.evidence_attachment = report.render_attachment(template)?;
        if report.output_bytes("") <= HISTORICAL_REPORT_BYTES {
            let body = report.render(template)?;
            if report.output_bytes(&body) <= HISTORICAL_REPORT_BYTES {
                return Ok(body);
            }
        }
        if report.items.len() <= 1 {
            return Err(ReportError::new(
                "PERSONAL_REPORT_TOO_LARGE",
                "完整事项及其依据超过报告上限，未发布不完整摘要",
            ));
        }
        if plan.and_then(model::legacy_compaction_prompt).is_some() {
            if !model::omit_lowest_priority(&mut report.items, &priorities) {
                return Err(ReportError::new(
                    "PERSONAL_REPORT_TOO_LARGE",
                    "下一步计划及其完整依据超过报告上限，未删除计划或截断依据",
                ));
            }
        } else {
            report.items.pop();
        }
        report.quality = "partial".into();
        if !report
            .gaps
            .iter()
            .any(|g| g.code == "PERSONAL_OUTPUT_REDUCED")
        {
            report.gaps.push(CoverageGap::new(
                "PERSONAL_OUTPUT_REDUCED",
                "publish",
                None,
                "部分完整事项及依据因报告大小限制未展开。",
            ));
        }
        report.retain_cited();
    }
}
