mod bounded;
mod planner;
pub(super) mod step;

pub use super::runner::generate;
use crate::reports::personal::{DAILY_COMPACT_PROMPT, DAILY_PROMPT};
pub(crate) use bounded::{PersonalPrompts, PublicationRules};
pub use planner::prepare_detailed_scan;
pub(crate) use planner::prepare_scan;
pub(crate) use step::legacy_compaction_prompt;
pub use step::{PersonalOutput, SCAN_PROMPT_DETAILED};
pub(crate) use validation::{omit_lowest_priority, source_priorities};

pub const SCAN_PROMPT_V9: &str = DAILY_PROMPT.1;
pub const COMPACT_PROMPT_V8: &str = DAILY_COMPACT_PROMPT.1;

// The public plan methods validate the frozen personal contract independently of execution.
pub(super) mod validation {
    use super::{
        bounded,
        step::{invalid_response as invalid, FrozenStep, PersonalOutput},
    };
    use crate::reports::personal::{
        body_chars, source_map, validate_item_sources, ItemKind, PersonalItem, Selection,
        StatementKind, MAX_BODY_CHARS, MAX_ITEMS, MAX_OVERVIEW_CHARS, MAX_SUMMARY_CHARS,
        MAX_SUMMARY_ITEMS,
    };
    use crate::{
        config::Llm,
        infra::json::canonical_json,
        model::plan::{PlannedStep, StepKind, BOUNDED_PLAN_VERSION, DETAILED_PLAN_VERSION},
        ReportError,
    };
    use serde::Deserialize;
    use serde_json::{json, Value};
    use std::collections::{BTreeMap, BTreeSet};

    impl PlannedStep {
        pub fn validate(&self, llm: &Llm) -> Result<(), ReportError> {
            self.validate_identity(llm)?;
            self.check_capacity(llm)
        }
        pub fn validate_identity(&self, llm: &Llm) -> Result<(), ReportError> {
            self.checked(llm).map(|_| ())
        }
        pub(in crate::model) fn checked(&self, llm: &Llm) -> Result<FrozenStep<'_>, ReportError> {
            if !matches!(
                self.version,
                6 | DETAILED_PLAN_VERSION | BOUNDED_PLAN_VERSION
            ) || self.kind != StepKind::PersonalSummary
                || self.revision > 1
                || self.logical_step.is_empty()
                || self.logical_step.len() > 128
            {
                return Err(ReportError::new(
                    "MODEL_PLAN_INVALID",
                    "模型计划版本或步骤无效",
                ));
            }
            // A completed call keeps its original output allowance even if today's
            // verified capacity is lower. Model identity and payload fields still match.
            let tokens = self.frozen_output_tokens()?;
            let frozen = FrozenStep::read(self)?;
            let (prompt_hash, schema_hash, request) = frozen.request(llm, tokens)?;
            if prompt_hash != self.prompt_sha256
                || schema_hash != self.schema_sha256
                || canonical_json(&request)? != self.bytes()?
            {
                return Err(ReportError::new(
                    "MODEL_PLAN_IDENTITY_MISMATCH",
                    "模型计划与提示词、配置或输入不一致",
                ));
            }
            Ok(frozen)
        }
    }

    impl FrozenStep<'_> {
        pub(in crate::model) fn reduce_output(
            &self,
            mut output: PersonalOutput,
            cap: usize,
            error: ReportError,
        ) -> Result<PersonalOutput, ReportError> {
            let priorities = source_priorities(&self.selection);
            while self.measure(&output.items)? > cap {
                if output.items.len() <= 1 || !omit_lowest_priority(&mut output.items, &priorities)
                {
                    if self.publication.is_some() {
                        return Err(ReportError::new(
                            "PERSONAL_REPORT_BODY_TOO_LONG",
                            format!(
                                "精简未能形成 1,500 字以内的完整事项和下一步（{}）",
                                error.code
                            ),
                        ));
                    }
                    return Err(error);
                }
                output.omitted += 1;
            }
            output.compaction_error = Some(error.code);
            Ok(output)
        }
    }

    pub(crate) fn source_priorities(selection: &Selection) -> BTreeMap<&str, u8> {
        selection
            .materials
            .iter()
            .map(|m| (m.source.source_id.as_str(), m.priority))
            .collect()
    }

    fn priority(item: &PersonalItem, priorities: &BTreeMap<&str, u8>) -> u8 {
        item.source_ids
            .iter()
            .filter_map(|id| priorities.get(id.as_str()).copied())
            .min()
            .unwrap_or(255)
    }

    /// Preserve action items and the original display order during last-resort omission.
    pub(crate) fn omit_lowest_priority(
        items: &mut Vec<PersonalItem>,
        priorities: &BTreeMap<&str, u8>,
    ) -> bool {
        let candidate = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.kind != ItemKind::NextStep)
            .max_by_key(|(index, item)| (priority(item, priorities), *index))
            .map(|(index, _)| index);
        if let Some(index) = candidate {
            items.remove(index);
            true
        } else {
            false
        }
    }

    pub(in crate::model) fn validate_response(
        step: &FrozenStep<'_>,
        value: Value,
    ) -> Result<PersonalOutput, ReportError> {
        let legacy = step.plan.version == 6;
        let mut items = response_items(value, step.draft.is_some(), legacy)?;
        validate_citations(&mut items, &step.selection)?;
        let original = items.len();
        if legacy {
            apply_legacy_limits(step, &mut items)?;
        } else if items
            .iter()
            .any(|item| item.title.chars().count() > MAX_OVERVIEW_CHARS)
        {
            return Err(invalid());
        }
        if let Some(draft) = &step.draft {
            validate_compaction(step, draft, &items)?;
        }
        Ok(PersonalOutput {
            omitted: original - items.len(),
            items,
            compaction_error: None,
        })
    }

    fn response_items(
        mut value: Value,
        compacting: bool,
        legacy: bool,
    ) -> Result<Vec<PersonalItem>, ReportError> {
        // The frozen personal request fixes the response format. Some providers omit
        // its version tag; explicit versions and all content still validate below.
        if let Some(object) = value.as_object_mut() {
            object.entry("schema_version").or_insert(json!(5));
        }
        if compacting {
            let items = value
                .get_mut("items")
                .and_then(Value::as_array_mut)
                .ok_or_else(invalid)?;
            for (index, item) in items.iter_mut().enumerate() {
                if item.as_object_mut().and_then(|item| item.remove("item_id"))
                    != Some(json!(index + 1))
                {
                    return Err(invalid());
                }
            }
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Response {
            schema_version: u32,
            items: Vec<PersonalItem>,
        }
        let response: Response = serde_json::from_value(value).map_err(|_| invalid())?;
        let items = response.items;
        if response.schema_version != 5 || (legacy && items.is_empty()) {
            return Err(invalid());
        }
        Ok(items)
    }

    fn validate_citations(
        items: &mut [PersonalItem],
        selection: &Selection,
    ) -> Result<(), ReportError> {
        let sources = source_map(selection.sources());
        for item in items.iter_mut() {
            let mut cited = item.source_ids.iter().filter_map(|id| {
                sources
                    .get(id.as_str())
                    .filter(|source| source.unverified())
            });
            let needs_confirmation = match item.statement_kind {
                StatementKind::Observed => cited.next().is_some(),
                // A user note cannot confirm a separate image transcription. Older frozen
                // inputs predate this backend and keep their original response validation.
                StatementKind::UserStatement => cited.any(|source| {
                    source.coverage_limits["evidence_audit"]["parser_version"].as_str()
                        == Some(daily_parsers::settings::OCR_BACKEND)
                }),
                StatementKind::Uncertain | StatementKind::Suggestion => false,
            };
            if needs_confirmation {
                item.statement_kind = StatementKind::Uncertain;
            }
        }
        validate_item_sources(items, &sources).map_err(|_| invalid())
    }

    fn apply_legacy_limits(
        step: &FrozenStep<'_>,
        items: &mut Vec<PersonalItem>,
    ) -> Result<(), ReportError> {
        let limits = &step.plan.target["summary_limits"];
        let compaction_cap = step.cap();
        let limited = compaction_cap.is_some() || !limits.is_null();
        let (max_items, max_chars) = if limited {
            (
                MAX_SUMMARY_ITEMS,
                compaction_cap.unwrap_or(MAX_SUMMARY_CHARS),
            )
        } else {
            (MAX_ITEMS, MAX_BODY_CHARS)
        };
        if limited && *limits != json!({"max_chars":max_chars,"max_items":max_items})
            || compaction_cap.is_some() && items.len() > max_items
        {
            return Err(invalid());
        }
        if compaction_cap.is_none()
            && (!limited || items.len() > max_items || body_chars(items) > max_chars)
        {
            let priorities = source_priorities(&step.selection);
            items.sort_by_key(|item| priority(item, &priorities));
            while items.len() > max_items || body_chars(items) > max_chars {
                items.pop();
            }
            if limited && items.is_empty() {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn validate_compaction(
        step: &FrozenStep<'_>,
        draft: &[PersonalItem],
        items: &[PersonalItem],
    ) -> Result<(), ReportError> {
        let legacy = step.publication.is_none();
        if items.len() != draft.len()
            || items.iter().zip(draft).any(|(item, prior)| {
                item.kind != prior.kind
                    || item.statement_kind != prior.statement_kind
                    || if legacy {
                        item.source_ids.iter().collect::<BTreeSet<_>>()
                            != prior.source_ids.iter().collect::<BTreeSet<_>>()
                    } else {
                        !bounded::keeps_content(item, prior)
                    }
            })
        {
            return Err(invalid());
        }
        if step.measure(items)? > step.cap().ok_or_else(invalid)? {
            return Err(if legacy {
                invalid()
            } else {
                ReportError::new(
                    "MODEL_COMPACTION_TOO_LONG",
                    "精简后的正文超过 1,500 个 Unicode 字符",
                )
            });
        }
        Ok(())
    }
}
