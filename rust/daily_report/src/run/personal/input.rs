use super::legacy::render_legacy_output;
use crate::{
    config::Llm,
    infra::{fs::reject_redirects, json::fingerprint},
    model::{
        personal::{self as model, PersonalPrompts, PublicationRules},
        plan::PlannedStep,
    },
    processing_cache::check_deadline,
    reports::{
        data::CoverageGap,
        personal::{
            material_labels, EvidenceAttachment, PersonalReport, Selection, DAILY_COMPACT_PROMPT,
            DAILY_PROMPT, DAILY_RENDER_TEMPLATE, MAX_BODY_CHARS,
        },
    },
    run::app::App,
    snapshots::{SnapshotRef, SnapshotStore},
    store::{RunRecord, RunStatus},
    types::{RunContext, RunPhase},
    ReportError,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fs, io::ErrorKind, path::Path, time::Instant};

const BOUNDED_INPUT_VERSION: u32 = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputFormat {
    LegacyV5,
    DetailedV6,
    BoundedV7,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalInput {
    pub version: u32,
    pub context: RunContext,
    pub selection: Selection,
    pub plan: Option<PlannedStep>,
    pub template: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompts: Option<PersonalPrompts>,
    pub input_fingerprint: String,
    pub recovery_fingerprint: String,
}

impl PersonalInput {
    fn format(&self) -> Result<InputFormat, ReportError> {
        match self.version {
            5 => Ok(InputFormat::LegacyV5),
            6 => Ok(InputFormat::DetailedV6),
            BOUNDED_INPUT_VERSION => Ok(InputFormat::BoundedV7),
            _ => Err(snapshot_mismatch("个人日报冻结输入或配置已改变")),
        }
    }

    pub(super) fn bounded(&self) -> bool {
        self.version == BOUNDED_INPUT_VERSION
    }

    fn fingerprint_fields(&self) -> serde_json::Value {
        let mut value = json!({
            "context": self.context, "selection": self.selection,
            "plan": self.plan, "template": self.template,
        });
        // Historical v5 snapshots used these four fields without a version tag.
        if self.version >= 6 {
            value["version"] = json!(self.version);
        }
        if let Some(prompts) = &self.prompts {
            value["prompts"] = json!(prompts);
        }
        value
    }

    pub(super) fn save(
        &mut self,
        snapshots: &SnapshotStore,
        kind: &str,
    ) -> Result<SnapshotRef, ReportError> {
        let mut value = self.fingerprint_fields();
        self.input_fingerprint = fingerprint(&value)?;
        value["version"] = json!(self.version);
        value["input_fingerprint"] = json!(self.input_fingerprint);
        value["recovery_fingerprint"] = json!(self.recovery_fingerprint);
        snapshots.put(&self.context.run_id, kind, &value)
    }

    /// Rebuild the published report shape from a frozen input and its model outcome.
    pub fn report(
        &self,
        root_alias: &str,
        generated: Option<Result<crate::model::personal::PersonalOutput, ReportError>>,
    ) -> PersonalReport {
        let mut report = PersonalReport::from_selection(&self.context, root_alias, &self.selection);
        report.schema_version = self.version.min(6);
        if let Some(plan) = self.plan.as_ref().filter(|_| self.version >= 6) {
            for source in &mut report.sources {
                let sent = plan.source_map.get(&source.source_id).is_some();
                source.model_chars = if sent { source.excerpt_chars } else { 0 };
                source.model_truncated = !sent;
            }
        }
        let summarized = matches!(generated, Some(Ok(_)));
        let mut gap = |code, message| {
            report
                .gaps
                .push(CoverageGap::new(code, "model", None, message))
        };
        match generated {
            Some(Ok(output)) => {
                report.items = output.items;
                if let Some(code) = output.compaction_error {
                    gap(
                        code,
                        "摘要精简未完成，已按完整事项保底减量并保留下一步计划。",
                    );
                }
                if output.omitted > 0 {
                    gap("PERSONAL_OUTPUT_REDUCED", "部分完整事项因篇幅限制未展开。");
                }
            }
            Some(Err(e)) => gap(e.code, "模型未形成有效总结，用户原文及材料范围已保留。"),
            None => {}
        }
        if report.items.is_empty() && !self.selection.materials.is_empty() {
            gap(
                "PERSONAL_SUMMARY_UNAVAILABLE",
                "尚无可用事项总结，不能据此确认工作成果。",
            );
        }
        if self.bounded() && self.plan.is_some() {
            let attaching = report
                .sources
                .iter()
                .filter(|source| source.model_truncated)
                .count();
            if attaching > 0 {
                report.gaps.push(CoverageGap::new(
                    "REQUEST_MATERIAL_BOUNDED",
                    "selection",
                    None,
                    &format!("{attaching} 个已采纳材料块因模型请求容量限额仅写入完整依据。"),
                ));
            }
        }
        if !report.gaps.is_empty() {
            report.quality = "partial".into();
        } else if summarized && !report.selection.partial() {
            report.quality = "complete".into();
        }
        if self.version == 5 {
            report.retain_cited();
        }
        report
    }

    pub fn render_output(&self, report: &mut PersonalReport) -> Result<String, ReportError> {
        self.render_with_attachment(report, None)
    }

    pub(super) fn render_with_attachment(
        &self,
        report: &mut PersonalReport,
        attachment: Option<EvidenceAttachment>,
    ) -> Result<String, ReportError> {
        // Both newer inputs publish report schema 6. Only the frozen input identifies its layout.
        match self.format()? {
            InputFormat::BoundedV7 => {
                report.evidence_attachment = Some(match attachment {
                    Some(attachment) => attachment,
                    None => self.bounded_attachment(&report.root_alias)?,
                });
                report.render_bounded_output(&self.template, false)
            }
            InputFormat::DetailedV6 => report.render_detailed_output(&self.template),
            InputFormat::LegacyV5 => {
                render_legacy_output(report, &self.template, &self.selection, self.plan.as_ref())
            }
        }
    }

    pub(super) fn bounded_attachment(
        &self,
        root_alias: &str,
    ) -> Result<EvidenceAttachment, ReportError> {
        PersonalReport::from_selection(&self.context, root_alias, &self.selection)
            .prepare_bounded_attachment(&self.template)
    }

    fn publication_rules(
        &self,
        attachment: &EvidenceAttachment,
    ) -> Result<PublicationRules, ReportError> {
        Ok(PublicationRules {
            prompts: self
                .prompts
                .clone()
                .ok_or_else(|| snapshot_mismatch("冻结输入缺少活动提示词"))?,
            template: self.template.clone(),
            evidence_link: attachment.link(&self.context.target_date.to_string()),
            labels: material_labels(self.selection.sources()),
            max_chars: MAX_BODY_CHARS,
        })
    }

    fn prepare_plan(
        &mut self,
        llm: &Llm,
        publication: Option<&PublicationRules>,
    ) -> Result<(), ReportError> {
        match model::prepare_scan(llm, &self.context, &self.selection, publication) {
            Ok(plan) => {
                let total = self.selection.materials.len();
                let sent = plan
                    .source_map
                    .as_object()
                    .map_or(0, |sources| sources.len());
                if publication.is_none() && sent < total {
                    self.selection.gaps.push(CoverageGap::new(
                        "REQUEST_MATERIAL_BOUNDED",
                        "selection",
                        None,
                        &format!("已冻结 {total} 个材料块，其中 {sent} 个进入模型请求，其余作为补充依据。"),
                    ));
                }
                self.plan = Some(plan);
            }
            Err(e) if publication.is_none() => self.selection.gaps.push(CoverageGap::new(
                e.code,
                "model",
                None,
                "模型输入未能准备，本次保留有限材料说明。",
            )),
            Err(e) => return Err(e),
        }
        Ok(())
    }
}

fn snapshot_mismatch(message: &str) -> ReportError {
    ReportError::new("SNAPSHOT_CONTEXT_MISMATCH", message)
}

fn read_template(config_dir: &Path, (name, default): (&str, &str)) -> Result<String, ReportError> {
    let path = config_dir.join("templates").join(name);
    reject_redirects(&path, "TEMPLATE_PATH_REDIRECTED")?;
    match fs::read_to_string(&path) {
        Ok(text) if !text.trim().is_empty() => Ok(text),
        Ok(_) => Err(ReportError::new(
            "TEMPLATE_OVERRIDE_INVALID",
            format!("{name} 为空"),
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(default.into()),
        Err(error) => Err(ReportError::new(
            "TEMPLATE_OVERRIDE_INVALID",
            format!("{name}：{error}"),
        )),
    }
}

pub(in crate::run) fn new_input(
    app: &App,
    context: RunContext,
    selection: Selection,
) -> Result<PersonalInput, ReportError> {
    let config_dir = &app.config.config_dir;
    Ok(PersonalInput {
        version: BOUNDED_INPUT_VERSION,
        context,
        selection,
        plan: None,
        template: read_template(config_dir, DAILY_RENDER_TEMPLATE)?,
        prompts: Some(PersonalPrompts {
            summary: read_template(config_dir, DAILY_PROMPT)?,
            compaction: read_template(config_dir, DAILY_COMPACT_PROMPT)?,
        }),
        input_fingerprint: String::new(),
        recovery_fingerprint: app.fingerprint(true)?,
    })
}

pub(crate) fn prepare_model_check(
    app: &App,
    context: &RunContext,
    selection: Selection,
) -> Result<PlannedStep, ReportError> {
    let input = new_input(app, context.clone(), selection)?;
    let attachment = input.bounded_attachment(&app.config.report.root_alias)?;
    model::prepare_scan(
        &app.config.llm,
        &input.context,
        &input.selection,
        Some(&input.publication_rules(&attachment)?),
    )
}

pub(super) struct FrozenPersonalInput {
    run: RunRecord,
    reference: SnapshotRef,
    input: PersonalInput,
}

impl FrozenPersonalInput {
    pub(super) fn load(
        app: &App,
        id: &str,
        snapshots: &SnapshotStore,
        just_saved: Option<(SnapshotRef, PersonalInput)>,
    ) -> Result<Self, ReportError> {
        let run = app.store.get(id)?;
        let expired = || ReportError::new("PERSONAL_INPUT_EXPIRED", "个人日报临时输入已过期");
        let reference = SnapshotRef {
            path: run.snapshot_path.clone().ok_or_else(expired)?,
            sha256: run.snapshot_sha256.clone().ok_or_else(expired)?,
        };
        let input = match just_saved {
            Some((saved, input)) if saved == reference => input,
            _ => {
                let value = snapshots.read(&reference).map_err(|e| {
                    if e.code == "SNAPSHOT_MISSING" {
                        expired()
                    } else {
                        e
                    }
                })?;
                let input: PersonalInput = serde_json::from_value(value)?;
                input.context.validate()?;
                input.selection.validate()?;
                if input.input_fingerprint != fingerprint(&input.fingerprint_fields())? {
                    return Err(snapshot_mismatch("个人日报冻结输入指纹不符"));
                }
                input
            }
        };
        if (input.format()? == InputFormat::BoundedV7) != input.prompts.is_some()
            || input
                .plan
                .as_ref()
                .is_some_and(|plan| plan.version != input.version + 1)
            || input.context.run_id != id
            || run.input_fingerprint.as_deref() != Some(&input.input_fingerprint)
            || !app
                .config
                .matches_personal_fingerprint(&input.recovery_fingerprint, true)?
        {
            return Err(snapshot_mismatch("个人日报冻结输入或配置已改变"));
        }
        Ok(Self {
            run,
            reference,
            input,
        })
    }

    pub(super) fn into_report_input(
        self,
        app: &App,
        snapshots: &SnapshotStore,
        deadline: Instant,
    ) -> Result<(RunRecord, PersonalInput, Option<EvidenceAttachment>), ReportError> {
        let Self {
            run,
            reference,
            mut input,
        } = self;
        let (attachment, publication) = if input.bounded() {
            check_deadline(deadline)?;
            let attachment = input.bounded_attachment(&app.config.report.root_alias)?;
            let publication = input.publication_rules(&attachment)?;
            (Some(attachment), Some(publication))
        } else {
            (None, None)
        };
        if reference.matches_kind(&input.context.run_id, "personal-materials") {
            if input.version < 6
                || input.plan.is_some()
                || run.phase != RunPhase::Prepared
                || !matches!(run.status, RunStatus::Running)
            {
                return Err(ReportError::new(
                    "RUN_PHASE_INVALID",
                    "当前状态不能为冻结材料选材",
                ));
            }
            if input.context.config_fingerprint != run.config_fingerprint
                || !app
                    .config
                    .matches_personal_fingerprint(&run.config_fingerprint, false)?
            {
                return Err(ReportError::new(
                    "RECOVERY_CONFIG_CHANGED",
                    "选材需要原运行配置",
                ));
            }
            check_deadline(deadline)?;
            input.prepare_plan(&app.config.llm, publication.as_ref())?;
            check_deadline(deadline)?;
            let planned = input.save(snapshots, "personal-input")?;
            app.store
                .freeze_personal_plan(&run, &planned, &input.input_fingerprint, Utc::now())?;
            // Recovery uses the committed final input even if removing the old materials fails.
            if let Some(session) = &app.processing {
                session.quota.remove(&snapshots.root.join(reference.path))?;
            }
        }
        if let Some(publication) = &publication {
            match &input.plan {
                Some(plan) if plan.target["publication"] != serde_json::to_value(publication)? => {
                    return Err(snapshot_mismatch("冻结计划与完整依据或渲染模板不一致"));
                }
                None if !input.selection.materials.is_empty() => {
                    return Err(snapshot_mismatch("冻结输入缺少模型计划"));
                }
                _ => {}
            }
        }
        Ok((run, input, attachment))
    }
}
