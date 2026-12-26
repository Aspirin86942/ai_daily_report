use super::bounded::PublicationRules;
use crate::{
    config::Llm,
    infra::json::{canonical_json, digest, valid_hash},
    model::plan::{
        payload, PlannedStep, StepKind, BOUNDED_PLAN_VERSION, DETAILED_PLAN_VERSION,
        LEGACY_PLAN_VERSION,
    },
    reports::personal::{
        body_chars, source_map, validate_item_sources, Material, PersonalItem, Selection,
        HISTORICAL_REPORT_BYTES, MAX_REPORT_BYTES, MAX_SUMMARY_CHARS, MAX_SUMMARY_CHARS_EXTENDED,
        MAX_SUMMARY_ITEMS,
    },
    types::RunContext,
    ReportError,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::borrow::Cow;

const LEGACY_PROMPT: &str = include_str!("../../../../../templates/personal_daily_prompt_v5.md");
const PROMPT: &str = include_str!("../../../../../templates/personal_daily_prompt_v5_compact.md");
const SCAN_PROMPT: &str = include_str!("../../../../../templates/personal_daily_scan_prompt_v5.md");
const SCAN_COMPACT_PROMPT: &str =
    include_str!("../../../../../templates/personal_daily_scan_prompt_v6.md");
const COMPACT_PROMPT: &str =
    include_str!("../../../../../templates/personal_daily_compact_prompt_v6.md");
/// Prompt versions 6/7 keep the 420–560 target but allow the 1,500-character ceiling.
const SCAN_PROMPT_EXTENDED: &str =
    include_str!("../../../../../templates/personal_daily_scan_prompt_v7.md");
const COMPACT_PROMPT_EXTENDED: &str =
    include_str!("../../../../../templates/personal_daily_compact_prompt_v7.md");
pub const SCAN_PROMPT_DETAILED: &str =
    include_str!("../../../../../templates/personal_daily_scan_prompt_v8.md");
pub(super) const RESPONSE_SCHEMA_VERSION: u32 = 5;
const SUMMARY_STEP: &str = "personal_summary";
const COMPACTION_STEP: &str = "personal_summary.compact";

// 同一组配对同时约束新计划和回放。v6 的多版提示词及压缩子步骤由 legacy_prompt 解析。
struct ScanFormat {
    plan_version: u32,
    prompt_version: u32,
    capacity: usize,
}

const DETAILED: ScanFormat = ScanFormat {
    plan_version: DETAILED_PLAN_VERSION,
    prompt_version: 8,
    capacity: HISTORICAL_REPORT_BYTES,
};
const BOUNDED: ScanFormat = ScanFormat {
    plan_version: BOUNDED_PLAN_VERSION,
    prompt_version: 9,
    capacity: MAX_REPORT_BYTES,
};

pub(super) fn summary_step(
    llm: &Llm,
    context: &RunContext,
    publication: Option<&PublicationRules>,
    output_tokens: u64,
) -> Result<PlannedStep, ReportError> {
    let format = if publication.is_some() {
        BOUNDED
    } else {
        DETAILED
    };
    let mut target = json!({
        "date": context.target_date,
        "window_start_utc": context.window_start_utc,
        "window_end_utc": context.window_end_utc,
        "selection": Selection::default(),
        "summary_prompt_version": format.prompt_version,
    });
    if let Some(publication) = publication {
        target["publication"] = serde_json::to_value(publication)?;
    }
    let mut step = PlannedStep {
        version: format.plan_version,
        kind: StepKind::PersonalSummary,
        logical_step: SUMMARY_STEP.into(),
        revision: 0,
        parent_sha256: None,
        prompt_sha256: String::new(),
        schema_sha256: String::new(),
        target,
        entries: vec![],
        facts: vec![],
        source_map: json!({}),
        coverage: json!({}),
        output_capacity_bytes: format.capacity,
        request: Value::Null,
    };
    // 先冻结无材料的请求，选材时才能扣除准确的提示词、契约及请求头开销。
    freeze_request(&mut step, llm, output_tokens)?;
    Ok(step)
}

use invalid_response as invalid;

fn historical_prompt<'a>(template: &'a str, request: &Value) -> Cow<'a, str> {
    let frozen_crlf = request["messages"][0]["content"]
        .as_str()
        .is_some_and(|system| system.contains("\r\n"));
    if frozen_crlf {
        Cow::Owned(template.replace("\r\n", "\n").replace('\n', "\r\n"))
    } else if template.contains("\r\n") {
        Cow::Owned(template.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(template)
    }
}

fn schema() -> Value {
    json!({"schema_version":RESPONSE_SCHEMA_VERSION,"items":[{"title":"简短标题","text":"事项正文",
        "kind":"progress|attention|next_step","statement_kind":"observed|user_statement|uncertain|suggestion","source_ids":["输入来源编号"]}]})
}

enum LegacyCompaction {
    Disabled,
    /// Character limit and the version of the corresponding compaction prompt.
    Summary(usize, u64),
    Draft(usize),
}

fn legacy_prompt(plan: &PlannedStep) -> Option<(&'static str, LegacyCompaction)> {
    use LegacyCompaction::{Disabled, Draft, Summary};
    let Some(tag) = plan.target.get("summary_prompt_version") else {
        return Some((LEGACY_PROMPT, Disabled));
    };
    Some(match tag.as_u64()? {
        2 => (PROMPT, Disabled),
        3 => (SCAN_PROMPT, Disabled),
        4 => (SCAN_COMPACT_PROMPT, Summary(MAX_SUMMARY_CHARS, 5)),
        5 => (COMPACT_PROMPT, Draft(MAX_SUMMARY_CHARS)),
        6 => (SCAN_PROMPT_EXTENDED, Summary(MAX_SUMMARY_CHARS_EXTENDED, 7)),
        7 => (COMPACT_PROMPT_EXTENDED, Draft(MAX_SUMMARY_CHARS_EXTENDED)),
        _ => return None,
    })
}

pub(crate) fn legacy_compaction_prompt(plan: &PlannedStep) -> Option<u64> {
    match legacy_prompt(plan)? {
        (_, LegacyCompaction::Summary(_, child)) => Some(child),
        _ => None,
    }
}

pub(super) fn request_source(material: &Material, detailed: bool) -> Value {
    let source = &material.source;
    let mut value = json!({
        "source_id":source.source_id,"path":source.relative_path,"source_kind":source.source_kind,
        "text_unverified":source.unverified(),"text":material.text
    });
    value["parts"] = material
        .evidence
        .iter()
        .map(|e| json!({"side":e.side,"start":e.input_start,"end":e.input_end,"ranges":e.ranges}))
        .collect();
    if detailed {
        if let Some(context) = source.coverage_limits["personal"].get("context") {
            value["context"] = context.clone();
        }
    }
    value
}

pub(super) fn freeze_request(
    step: &mut PlannedStep,
    llm: &Llm,
    output_tokens: u64,
) -> Result<(), ReportError> {
    (step.prompt_sha256, step.schema_sha256, step.request) =
        FrozenStep::read(step)?.request(llm, output_tokens)?;
    Ok(())
}

/// Decode the same evidence and draft for request identity, response validation and replay.
pub(in crate::model) struct FrozenStep<'a> {
    pub(in crate::model) plan: &'a PlannedStep,
    pub(super) selection: Selection,
    legacy: Option<(&'static str, LegacyCompaction)>,
    pub(super) publication: Option<PublicationRules>,
    pub(super) draft: Option<Vec<PersonalItem>>,
}

impl<'a> FrozenStep<'a> {
    pub(super) fn read(plan: &'a PlannedStep) -> Result<Self, ReportError> {
        let selection = Selection::deserialize(&plan.target["selection"])?;
        if plan.version == BOUNDED_PLAN_VERSION {
            selection.validate()?;
        } else {
            selection.validate_historical(false)?;
        }
        let sources = source_map(selection.sources());
        if plan.source_map != serde_json::to_value(&sources)?
            || !plan.entries.is_empty()
            || !plan.facts.is_empty()
        {
            return Err(ReportError::new(
                "MODEL_PLAN_IDENTITY_MISMATCH",
                "个人日报来源与冻结材料不一致",
            ));
        }
        let bounded_compaction =
            plan.version == BOUNDED_PLAN_VERSION && plan.logical_step == COMPACTION_STEP;
        let (legacy, publication) = if plan.version == LEGACY_PLAN_VERSION {
            (legacy_prompt(plan), None)
        } else {
            (None, validate_shape(plan, &selection, bounded_compaction)?)
        };
        let compacting =
            bounded_compaction || matches!(legacy, Some((_, LegacyCompaction::Draft(_))));
        let draft = if compacting {
            let items = Vec::<PersonalItem>::deserialize(&plan.target["summary_draft"])?;
            validate_item_sources(&items, &sources)?;
            if items.is_empty() || publication.is_none() && items.len() > MAX_SUMMARY_ITEMS {
                return Err(invalid());
            }
            Some(items)
        } else {
            None
        };
        Ok(Self {
            plan,
            selection,
            legacy,
            publication,
            draft,
        })
    }

    pub(super) fn cap(&self) -> Option<usize> {
        match self.legacy {
            Some((_, LegacyCompaction::Summary(cap, _) | LegacyCompaction::Draft(cap))) => {
                Some(cap)
            }
            _ => self.publication.as_ref().map(|rules| rules.max_chars),
        }
    }

    pub(super) fn measure(&self, items: &[PersonalItem]) -> Result<usize, ReportError> {
        self.publication
            .as_ref()
            .map_or_else(|| Ok(body_chars(items)), |rules| rules.body_chars(items))
    }

    fn prompt(&self) -> Result<Cow<'_, str>, ReportError> {
        if let Some(rules) = &self.publication {
            return Ok(Cow::Borrowed(if self.draft.is_some() {
                &rules.prompts.compaction
            } else {
                &rules.prompts.summary
            }));
        }
        let template = match &self.legacy {
            Some((template, _)) => *template,
            None if self.plan.version == DETAILED_PLAN_VERSION => SCAN_PROMPT_DETAILED,
            None => {
                return Err(ReportError::new(
                    "MODEL_PLAN_INVALID",
                    "个人日报提示词版本无效",
                ))
            }
        };
        Ok(historical_prompt(template, &self.plan.request))
    }

    pub(super) fn request(
        &self,
        llm: &Llm,
        output_tokens: u64,
    ) -> Result<(String, String, Value), ReportError> {
        let prompt = self.prompt()?;
        let mut response_schema = schema();
        let mut input = json!({"date":self.plan.target["date"]});
        if let Some(draft) = &self.draft {
            response_schema["items"][0]["item_id"] = json!(1);
            let mut identified = serde_json::to_value(draft)?;
            for (index, item) in identified.as_array_mut().unwrap().iter_mut().enumerate() {
                item["item_id"] = json!(index + 1);
            }
            let draft_chars = self.measure(draft)?;
            let cap = self.cap().ok_or_else(invalid)?;
            if self.publication.is_some() && draft_chars <= cap {
                return Err(invalid());
            }
            input["draft_items"] = identified;
            input["draft_chars"] = json!(draft_chars);
            input["max_chars"] = json!(cap);
            if self.publication.is_none() {
                input["target_chars"] = json!(560);
            }
        } else {
            let detailed = self.plan.version != LEGACY_PLAN_VERSION;
            input["sources"] = Value::Array(
                self.selection
                    .materials
                    .iter()
                    .map(|material| request_source(material, detailed))
                    .collect(),
            );
            if let Some(rules) = &self.publication {
                input["max_chars"] = json!(rules.max_chars);
            }
        }
        Ok((
            digest(prompt.as_bytes()),
            digest(&canonical_json(&response_schema)?),
            payload(
                llm,
                format!("{prompt}\n{response_schema}"),
                input,
                output_tokens,
            )?,
        ))
    }
}

#[derive(Debug)]
pub struct PersonalOutput {
    pub items: Vec<PersonalItem>,
    pub omitted: usize,
    pub compaction_error: Option<&'static str>,
}

fn validate_shape(
    step: &PlannedStep,
    selection: &Selection,
    compacting: bool,
) -> Result<Option<PublicationRules>, ReportError> {
    let bounded = step.version == BOUNDED.plan_version;
    let format = if bounded { BOUNDED } else { DETAILED };
    let fields = 5 + usize::from(bounded) + usize::from(compacting);
    let invalid = || {
        ReportError::new(
            "MODEL_PLAN_INVALID",
            if bounded {
                "限长日报的冻结模型计划无效"
            } else {
                "详细日报的冻结模型计划无效"
            },
        )
    };
    let date = step.target["date"].as_str().ok_or_else(invalid)?;
    if step.target["summary_prompt_version"] != format.prompt_version
        || step
            .target
            .as_object()
            .is_none_or(|target| target.len() != fields)
        || ["window_start_utc", "window_end_utc"]
            .iter()
            .any(|key| !step.target[key].is_string())
        || if compacting {
            !step.target["summary_draft"].is_array()
                || !step.parent_sha256.as_deref().is_some_and(valid_hash)
        } else {
            step.logical_step != SUMMARY_STEP || step.parent_sha256.is_some()
        }
        || step.revision != 0
        || step.coverage != json!({})
        // 早期 v8 计划使用历史容量，不能在回放时按现行上限重写。
        || (step.output_capacity_bytes != format.capacity
            && step.output_capacity_bytes != HISTORICAL_REPORT_BYTES)
    {
        return Err(invalid());
    }
    let publication = bounded
        .then(|| PublicationRules::deserialize(&step.target["publication"]))
        .transpose()
        .map_err(|_| invalid())?;
    if publication
        .as_ref()
        .is_some_and(|rules| !rules.valid_for(date, selection))
    {
        return Err(invalid());
    }
    Ok(publication)
}

pub fn invalid_response() -> ReportError {
    ReportError::new("MODEL_RESPONSE_INVALID", "模型响应结构、内容范围或引用无效")
}

impl FrozenStep<'_> {
    pub(in crate::model) fn needs_compaction(
        &self,
        items: &[PersonalItem],
    ) -> Result<Option<usize>, ReportError> {
        let Some(cap) = self
            .cap()
            .filter(|_| self.draft.is_none() && !items.is_empty())
        else {
            return Ok(None);
        };
        Ok((self.measure(items)? > cap).then_some(cap))
    }

    pub(in crate::model) fn compaction_step(
        &self,
        llm: &Llm,
        items: &[PersonalItem],
    ) -> Result<PlannedStep, ReportError> {
        let plan = self.plan;
        let mut compact = plan.clone();
        compact.logical_step = format!("{}.compact", plan.logical_step);
        compact.parent_sha256 = Some(plan.identity()?);
        if let Some(prompt) = legacy_compaction_prompt(plan) {
            compact.target["summary_prompt_version"] = json!(prompt);
        }
        compact.target["summary_draft"] = serde_json::to_value(items)?;
        // Derive the same child request on recovery. execute checks live limits before sending.
        freeze_request(&mut compact, llm, plan.frozen_output_tokens()?)?;
        Ok(compact)
    }
}
