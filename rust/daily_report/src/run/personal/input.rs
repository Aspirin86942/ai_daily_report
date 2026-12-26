use super::legacy::render_legacy_output;
use crate::{
    config::Llm,
    infra::{
        fs::reject_redirects,
        json::{canonical_fragment, json_digest, CanonicalRecords},
    },
    model::{
        personal::{self as model, PersonalPrompts, PublicationRules},
        plan::{PlannedStep, BOUNDED_PLAN_VERSION, DETAILED_PLAN_VERSION, LEGACY_PLAN_VERSION},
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
    snapshots::{SnapshotRef, SnapshotStore, PERSONAL_INPUT, PERSONAL_MATERIALS},
    store::{RunRecord, RunStatus},
    types::{RunContext, RunPhase},
    ReportError,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{
    value::{to_raw_value, RawValue},
    Map,
};
use std::{collections::BTreeMap, fs, io::ErrorKind, path::Path, time::Instant};

const BOUNDED_INPUT_VERSION: u32 = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InputFormat {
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

// 两个检查点只有计划和旧版缺口可能变化。原始材料只在这段冻结流程中复用。
pub(super) struct SavedInput {
    reference: SnapshotRef,
    input: PersonalInput,
    materials: Box<RawValue>,
}

impl SavedInput {
    pub(super) fn parts(&self) -> (&SnapshotRef, &PersonalInput) {
        (&self.reference, &self.input)
    }
}

// 字段顺序即规范 JSON 顺序。指纹计算省略两个指纹字段，v5 还省略版本号。
#[derive(Serialize)]
struct SnapshotFields<'a> {
    context: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_fingerprint: Option<&'a str>,
    plan: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompts: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_fingerprint: Option<&'a str>,
    selection: FrozenSelection<'a>,
    template: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<u32>,
}

#[derive(Serialize)]
struct FrozenSelection<'a> {
    gaps: Box<RawValue>,
    materials: &'a RawValue,
    summary: Box<RawValue>,
}

impl PersonalInput {
    pub(super) fn planned_selection(&self, plan: &PlannedStep) -> Result<Selection, ReportError> {
        let mismatch = || snapshot_mismatch("模型计划的材料与冻结输入不一致");
        let planned = Selection::deserialize(&plan.target["selection"]).map_err(|_| mismatch())?;
        let admitted: BTreeMap<_, _> = self
            .selection
            .materials
            .iter()
            .map(|item| (&item.source.source_id, item))
            .collect();
        for item in &planned.materials {
            if admitted.get(&item.source.source_id) != Some(&item) {
                return Err(mismatch());
            }
        }
        Ok(planned)
    }

    pub(super) fn format(&self) -> Result<InputFormat, ReportError> {
        match self.version {
            5 => Ok(InputFormat::LegacyV5),
            6 => Ok(InputFormat::DetailedV6),
            BOUNDED_INPUT_VERSION => Ok(InputFormat::BoundedV7),
            _ => Err(snapshot_mismatch("个人日报冻结输入或配置已改变")),
        }
    }

    fn fingerprint_fields<'a>(
        &'a self,
        materials: &'a RawValue,
    ) -> Result<SnapshotFields<'a>, ReportError> {
        fn sorted(value: &impl Serialize) -> Result<Box<RawValue>, ReportError> {
            canonical_fragment(&serde_json::to_value(value)?)
        }
        Ok(SnapshotFields {
            context: sorted(&self.context)?,
            input_fingerprint: None,
            plan: sorted(&self.plan)?,
            prompts: self.prompts.as_ref().map(sorted).transpose()?,
            recovery_fingerprint: None,
            selection: FrozenSelection {
                gaps: sorted(&self.selection.gaps)?,
                materials,
                summary: sorted(&self.selection.summary)?,
            },
            template: &self.template,
            version: (self.version >= 6).then_some(self.version),
        })
    }

    pub(super) fn save(
        mut self,
        snapshots: &SnapshotStore,
        dry_run: bool,
    ) -> Result<SavedInput, ReportError> {
        // 试扫和空材料无需选材，直接冻结最终输入。其余运行先保存全部材料。
        let kind = if dry_run || self.selection.materials.is_empty() {
            PERSONAL_INPUT
        } else {
            PERSONAL_MATERIALS
        };
        let materials = to_raw_value(&CanonicalRecords(&self.selection.materials))?;
        let bytes = self.snapshot_bytes(&materials)?;
        let reference = snapshots.put_bytes(&self.context.run_id, kind, &bytes)?;
        Ok(SavedInput {
            reference,
            input: self,
            materials,
        })
    }

    fn snapshot_bytes(&mut self, materials: &RawValue) -> Result<Vec<u8>, ReportError> {
        let mut fields = self.fingerprint_fields(materials)?;
        let fingerprint = json_digest(&fields)?;
        fields.version = Some(self.version);
        fields.input_fingerprint = Some(&fingerprint);
        fields.recovery_fingerprint = Some(&self.recovery_fingerprint);
        let mut bytes = Vec::with_capacity(materials.get().len() + fields.plan.get().len() + 8192);
        serde_json::to_writer(&mut bytes, &fields)?;
        self.input_fingerprint = fingerprint;
        Ok(bytes)
    }

    /// Rebuild the published report shape from a frozen input and its model outcome.
    pub fn report(
        &self,
        root_alias: &str,
        generated: Option<Result<model::PersonalOutput, ReportError>>,
    ) -> PersonalReport {
        self.build_report(root_alias, self.selection.clone(), generated)
    }

    /// 发布流程只组装一次。v7 移交选材后必须把已冻结的附件传给 render_with_attachment。
    pub(super) fn report_for_run(
        &mut self,
        root_alias: &str,
        generated: Option<Result<model::PersonalOutput, ReportError>>,
    ) -> Result<PersonalReport, ReportError> {
        let generated = match (self.format()?, generated) {
            // v5 渲染还要读原选材计算优先级。v6 由报告生成附件，v7 已提前冻结附件。
            (InputFormat::LegacyV5, result) => return Ok(self.report(root_alias, result)),
            (InputFormat::BoundedV7, Some(Err(error))) => return Err(error),
            (InputFormat::BoundedV7, Some(Ok(output))) if output.items.is_empty() => {
                return Err(ReportError::new(
                    "PERSONAL_SUMMARY_UNAVAILABLE",
                    "模型未形成有效事项总结",
                ))
            }
            (InputFormat::DetailedV6 | InputFormat::BoundedV7, result) => result,
        };
        let selection = std::mem::take(&mut self.selection);
        Ok(self.build_report(root_alias, selection, generated))
    }

    fn build_report(
        &self,
        root_alias: &str,
        selection: Selection,
        generated: Option<Result<model::PersonalOutput, ReportError>>,
    ) -> PersonalReport {
        let mut report = PersonalReport::from_owned_selection(&self.context, root_alias, selection);
        let format = self.format().ok();
        report.schema_version = match format {
            Some(InputFormat::LegacyV5) => 5,
            Some(InputFormat::DetailedV6 | InputFormat::BoundedV7) => 6,
            None => self.version.min(6),
        };
        if let Some(plan) = self.plan.as_ref().filter(|_| report.schema_version == 6) {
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
        if report.items.is_empty() && !report.sources.is_empty() {
            gap(
                "PERSONAL_SUMMARY_UNAVAILABLE",
                "尚无可用事项总结，不能据此确认工作成果。",
            );
        }
        if format == Some(InputFormat::BoundedV7) && self.plan.is_some() {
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
        if format == Some(InputFormat::LegacyV5) {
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
                report.render_bounded_output(&self.template, false, self.body_limit()?)
            }
            InputFormat::DetailedV6 => report.render_detailed_output(&self.template),
            InputFormat::LegacyV5 => {
                render_legacy_output(report, &self.template, &self.selection, self.plan.as_ref())
            }
        }
    }

    pub(super) fn render_preview(&self, report: &PersonalReport) -> Result<String, ReportError> {
        match self.format()? {
            InputFormat::BoundedV7 => {
                report.render_bounded_output(&self.template, true, self.body_limit()?)
            }
            InputFormat::LegacyV5 | InputFormat::DetailedV6 => {
                report.render_preview(&self.template)
            }
        }
    }

    fn body_limit(&self) -> Result<usize, ReportError> {
        self.prompts
            .as_ref()
            .and_then(PersonalPrompts::body_limit)
            .ok_or_else(|| snapshot_mismatch("冻结输入的正文上限无效"))
    }

    pub(super) fn bounded_attachment(
        &self,
        root_alias: &str,
    ) -> Result<EvidenceAttachment, ReportError> {
        let link = self
            .plan
            .as_ref()
            .and_then(|plan| plan.target["publication"]["evidence_link"].as_str());
        let mut report = PersonalReport::from_selection(&self.context, root_alias, &self.selection);
        // 附件来自完整选材，发送前先按正式报告的规则核对首块与后续块。
        report.schema_version = 6;
        report.prepare_bounded_attachment(self.body_limit()?, &self.template, link)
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
            max_chars: self.body_limit()?,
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
                let sent = plan.source_map.as_object().map_or(0, Map::len);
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
            body_max_chars: Some(MAX_BODY_CHARS),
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
    let rules = input.publication_rules(&attachment)?;
    model::prepare_scan(&app.config.llm, context, &input.selection, Some(&rules))
}

pub(super) struct FrozenPersonalInput {
    run: RunRecord,
    saved: SavedInput,
}

impl FrozenPersonalInput {
    pub(super) fn load(
        app: &App,
        id: &str,
        snapshots: &SnapshotStore,
        just_saved: Option<SavedInput>,
    ) -> Result<Self, ReportError> {
        let run = app.store.get(id)?;
        let expired = || ReportError::new("PERSONAL_INPUT_EXPIRED", "个人日报临时输入已过期");
        let reference = run.snapshot_reference().ok_or_else(expired)?;
        let saved = match just_saved {
            Some(saved) if saved.reference == reference => saved,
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
                // 保留原校验顺序，先检查材料与指纹，再判定未知版本。
                if input.version == BOUNDED_INPUT_VERSION {
                    input.selection.validate()?;
                } else {
                    input.selection.validate_historical(false)?;
                }
                let materials = to_raw_value(&CanonicalRecords(&input.selection.materials))?;
                let fields = input.fingerprint_fields(&materials)?;
                if input.input_fingerprint != json_digest(&fields)? {
                    return Err(snapshot_mismatch("个人日报冻结输入指纹不符"));
                }
                SavedInput {
                    reference,
                    input,
                    materials,
                }
            }
        };
        let input = &saved.input;
        let format = input.format()?;
        let expected_plan = match format {
            InputFormat::LegacyV5 => LEGACY_PLAN_VERSION,
            InputFormat::DetailedV6 => DETAILED_PLAN_VERSION,
            InputFormat::BoundedV7 => BOUNDED_PLAN_VERSION,
        };
        let plan_version = input.plan.as_ref().map(|plan| plan.version);
        if (format == InputFormat::BoundedV7) != input.prompts.is_some()
            || plan_version.is_some_and(|version| version != expected_plan)
            || input.context.run_id != id
            || run.input_fingerprint.as_deref() != Some(&input.input_fingerprint)
            || !app
                .config
                .matches_personal_fingerprint(&input.recovery_fingerprint, true)?
        {
            return Err(snapshot_mismatch("个人日报冻结输入或配置已改变"));
        }
        Ok(Self { run, saved })
    }

    pub(super) fn into_report_input(
        self,
        app: &App,
        snapshots: &SnapshotStore,
        deadline: Instant,
    ) -> Result<(RunRecord, PersonalInput, Option<EvidenceAttachment>), ReportError> {
        let Self { run, saved } = self;
        let SavedInput {
            reference,
            mut input,
            materials,
        } = saved;
        let format = input.format()?;
        let (attachment, publication) = if format == InputFormat::BoundedV7 {
            check_deadline(deadline)?;
            let attachment = input.bounded_attachment(&app.config.report.root_alias)?;
            let publication = input.publication_rules(&attachment)?;
            (Some(attachment), Some(publication))
        } else {
            (None, None)
        };
        if reference.matches_kind(&input.context.run_id, PERSONAL_MATERIALS) {
            if format == InputFormat::LegacyV5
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
            let bytes = input.snapshot_bytes(&materials)?;
            let planned = snapshots.put_bytes(&input.context.run_id, PERSONAL_INPUT, &bytes)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::AppConfig, infra::json::fingerprint, snapshots::canonical_json, types::new_run_id,
    };
    use serde_json::json;
    use std::collections::BTreeMap;

    fn fixture(now: chrono::DateTime<Utc>) -> (tempfile::TempDir, App) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("config")).unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        fs::write(
            root.path().join("config/settings.yaml"),
            "paths:\n  work_dir: work\nllm:\n  context_window_tokens: 64000\n  verified_max_output_tokens: 2048\n",
        )
        .unwrap();
        let config = AppConfig::load_with_env(root.path(), None, &BTreeMap::new()).unwrap();
        let app = App::open(config, now).unwrap();
        (root, app)
    }

    #[test]
    fn first_checkpoint_only_requires_planning_for_nonempty_live_input() {
        let now = Utc::now();
        let (_root, app) = fixture(now);
        let snapshots = super::super::snapshots(&app).unwrap();
        for (dry_run, empty, kind) in [
            (true, true, "personal-input"),
            (true, false, "personal-input"),
            (false, true, "personal-input"),
            (false, false, "personal-materials"),
        ] {
            let context = RunContext::new(
                new_run_id(),
                now,
                now.date_naive(),
                app.fingerprint(false).unwrap(),
            )
            .unwrap();
            let selection = if empty {
                Selection::default()
            } else {
                Selection::from_user_note("审批中".into(), now)
            };
            let input = new_input(&app, context, selection).unwrap();
            assert_eq!(input.version, 7);
            assert_eq!(input.selection.materials.is_empty(), empty);
            let saved = input.save(&snapshots, dry_run).unwrap();
            let (reference, input) = saved.parts();
            assert!(reference.matches_kind(&input.context.run_id, kind));
            assert_eq!(
                snapshots.read_bytes(reference).unwrap(),
                canonical_json(&json!(input)).unwrap()
            );
        }
    }

    #[test]
    fn historical_run_reuses_owned_materials_only_when_rendering_no_longer_needs_them() {
        for version in [5, 6] {
            let mut input: PersonalInput = serde_json::from_str(include_str!(
                "../../../tests/fixtures/retired/input-v5.json"
            ))
            .unwrap();
            if version == 6 {
                input.version = 6;
                input.template = crate::reports::personal::DETAILED_SCAN_TEMPLATE.to_owned();
                input.plan = None;
            }
            let mut replay = input.report("work", None);
            let original_body = input.render_output(&mut replay).unwrap();
            let original_preview = replay.render_preview(&input.template).unwrap();
            assert!(!input.selection.materials.is_empty());

            let mut report = input.report_for_run("work", None).unwrap();
            assert_eq!(input.selection.materials.is_empty(), version == 6);
            let body = input.render_output(&mut report).unwrap();
            assert_eq!(body, original_body);
            assert_eq!(input.render_preview(&report).unwrap(), original_preview);
            assert_eq!(json!(report), json!(replay));
        }
    }

    #[test]
    fn bounded_body_limit_is_frozen_and_legacy_prompt_bytes_are_unchanged() {
        let legacy = json!({"summary":"summary","compaction":"compact"});
        let mut prompts: PersonalPrompts = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(prompts.body_limit(), Some(1_500));
        assert_eq!(serde_json::to_value(&prompts).unwrap(), legacy);
        prompts.body_max_chars = Some(20_000);
        assert_eq!(prompts.body_limit(), Some(20_000));
        prompts.body_max_chars = Some(20_001);
        assert_eq!(prompts.body_limit(), None);
    }

    #[test]
    fn snapshot_bytes_match_the_original_envelope_before_and_after_planning() {
        let mut input: PersonalInput = serde_json::from_str(include_str!(
            "../../../tests/fixtures/retired/input-v5.json"
        ))
        .unwrap();
        let plan = input.plan.take().unwrap();
        let special = crate::infra::json::read_frozen_report_json(
            r#"{"z":1e-7,"a":[-0.0,1.2000,1e400,18446744073709551616],"\u0000key":{"\u0000ai_daily_report::frozen_number":"1.00"},"$serde_json::private::RawValue":"123"}"#,
        ).unwrap();
        input.selection.materials[0].source.coverage_limits = special.clone();
        input.template.push_str("\n文\\\"🙂\0");
        for version in 5..=7 {
            input.version = version;
            input.prompts = (version == 7).then(|| PersonalPrompts {
                summary: "summary\n".into(),
                compaction: "compact".into(),
                body_max_chars: None,
            });
            input.plan = None;
            let materials = to_raw_value(&CanonicalRecords(&input.selection.materials)).unwrap();
            for planned in [false, true] {
                if planned {
                    let mut step = plan.clone();
                    step.version = version + 1;
                    step.facts.push(special.clone());
                    input.plan = Some(step);
                    input.selection.gaps.push(CoverageGap::new(
                        "TEST",
                        "selection",
                        None,
                        "changed",
                    ));
                }
                let mut expected = json!(&input);
                let fields = expected.as_object_mut().unwrap();
                fields.remove("recovery_fingerprint");
                fields.remove("input_fingerprint");
                if version == 5 {
                    fields.remove("version");
                }
                let bytes = input.snapshot_bytes(&materials).unwrap();
                assert_eq!(input.input_fingerprint, fingerprint(&expected).unwrap());
                assert_eq!(bytes, canonical_json(&json!(&input)).unwrap());
            }
        }
    }

    #[test]
    fn frozen_input_preserves_version_pairs_fingerprints_and_error_order() {
        let now = Utc::now();
        let (_root, app) = fixture(now);
        let snapshots = super::super::snapshots(&app).unwrap();
        let load = |version, plan_version: Option<u32>, prompts: bool, corrupt: bool| {
            let id = new_run_id();
            let context = RunContext::new(
                id.clone(),
                now,
                now.date_naive(),
                app.fingerprint(false).unwrap(),
            )
            .unwrap();
            let selection = Selection::from_user_note("审批中".into(), now);
            let mut input = new_input(&app, context, selection).unwrap();
            input.version = version;
            if !prompts {
                input.prompts = None;
            }
            if let Some(plan_version) = plan_version {
                let mut plan =
                    model::prepare_detailed_scan(&app.config.llm, &input.context, &input.selection)
                        .unwrap();
                plan.version = plan_version;
                input.plan = Some(plan);
            }
            assert_eq!(input.report("work", None).schema_version, version.min(6));
            let mut fields = json!({
                "context": input.context, "selection": input.selection,
                "plan": input.plan, "template": input.template,
            });
            if version >= 6 {
                fields["version"] = json!(version);
            }
            if prompts {
                fields["prompts"] = json!(input.prompts);
            }
            let SavedInput {
                mut reference,
                mut input,
                ..
            } = input.save(&snapshots, true).unwrap();
            assert!(reference.matches_kind(&id, "personal-input"));
            assert_eq!(input.input_fingerprint, fingerprint(&fields).unwrap());
            assert_eq!(
                snapshots.read_bytes(&reference).unwrap(),
                canonical_json(&json!(input)).unwrap()
            );
            if corrupt {
                input.input_fingerprint.clear();
                reference = snapshots.put(&id, "personal-input", &json!(input)).unwrap();
            }
            app.store
                .create_personal(&input.context, "report", &id, None, now)
                .unwrap();
            app.store
                .prepare(&id, &reference, &input.input_fingerprint, &[], now)
                .unwrap();
            FrozenPersonalInput::load(&app, &id, &snapshots, None)
        };
        for (version, expected_plan, schema, prompts) in
            [(5, 6, 5, false), (6, 7, 6, false), (7, 8, 6, true)]
        {
            for plan in [None, Some(6), Some(7), Some(8)] {
                let result = load(version, plan, prompts, false);
                if plan.is_none() || plan == Some(expected_plan) {
                    let input = result.unwrap().saved.input;
                    assert_eq!(input.report("work", None).schema_version, schema);
                } else {
                    assert_eq!(result.err().unwrap().code, "SNAPSHOT_CONTEXT_MISMATCH");
                }
            }
            let wrong_prompts = load(version, Some(expected_plan), !prompts, false);
            assert_eq!(
                wrong_prompts.err().unwrap().code,
                "SNAPSHOT_CONTEXT_MISMATCH"
            );
        }
        for version in [4, u32::MAX] {
            for corrupt in [false, true] {
                let error = load(version, Some(8), true, corrupt).err().unwrap();
                assert_eq!(error.code, "SNAPSHOT_CONTEXT_MISMATCH");
                assert_eq!(
                    error.message,
                    if corrupt {
                        "个人日报冻结输入指纹不符"
                    } else {
                        "个人日报冻结输入或配置已改变"
                    }
                );
            }
        }
    }
}
