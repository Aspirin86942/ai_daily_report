use super::{
    bounded::PublicationRules,
    step::{
        freeze_request, request_source, BOUNDED_PROMPT_VERSION, DETAILED_PROMPT_VERSION,
        SUMMARY_STEP,
    },
};
use crate::{
    config::Llm,
    infra::json::canonical_json,
    model::plan::{
        request_too_large, PlannedStep, StepKind, BOUNDED_PLAN_VERSION, DETAILED_PLAN_VERSION,
    },
    reports::personal::{
        source_map, Material, Selection, HISTORICAL_REPORT_BYTES, MAX_REPORT_BYTES,
    },
    types::RunContext,
    ReportError,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Freeze the complete evidence blocks that actually fit one detailed summary request.
pub fn prepare_detailed_scan(
    llm: &Llm,
    context: &RunContext,
    full: &Selection,
) -> Result<PlannedStep, ReportError> {
    prepare_scan(llm, context, full, None)
}

pub(crate) fn prepare_scan(
    llm: &Llm,
    context: &RunContext,
    full: &Selection,
    publication: Option<&PublicationRules>,
) -> Result<PlannedStep, ReportError> {
    let (version, prompt_version) = if publication.is_some() {
        full.validate_admission()?;
        (BOUNDED_PLAN_VERSION, BOUNDED_PROMPT_VERSION)
    } else {
        full.validate_historical(true)?;
        (DETAILED_PLAN_VERSION, DETAILED_PROMPT_VERSION)
    };
    let mut target = json!({"date":context.target_date,"window_start_utc":context.window_start_utc,
        "window_end_utc":context.window_end_utc,"selection":Selection::default(),
        "summary_prompt_version":prompt_version});
    if let Some(publication) = publication {
        target["publication"] = serde_json::to_value(publication)?;
    }
    let mut step = PlannedStep {
        version,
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
        output_capacity_bytes: if publication.is_some() {
            MAX_REPORT_BYTES
        } else {
            HISTORICAL_REPORT_BYTES
        },
        request: Value::Null,
    };
    let output_tokens = llm
        .max_tokens
        .min(llm.verified_max_output_tokens.unwrap_or(llm.max_tokens));
    freeze_request(&mut step, llm, output_tokens)?;
    let remaining = step
        .byte_limit(llm)?
        .checked_sub(step.bytes()?.len())
        .ok_or_else(request_too_large)?;
    if full.materials.is_empty() {
        step.target["selection"] = serde_json::to_value(full)?;
        return Ok(step);
    }

    let (included, file_count) = choose_blocks(&full.materials, remaining)?;
    let mut summary = full.summary.clone();
    summary.selected_chars = 0;
    summary.selected_files = file_count;
    let mut materials = Vec::new();
    for (material, included) in full.materials.iter().zip(included) {
        let path = material.source.relative_path.as_deref();
        if included {
            materials.push(material);
            summary.selected_chars += material.source.excerpt_chars;
        } else {
            if summary.omissions.get("budget") == Some(&u64::MAX) {
                return Err(ReportError::new(
                    "PERSONAL_REPORT_INVALID",
                    "预算省略材料计数超出范围",
                ));
            }
            summary.omit("budget", path.unwrap_or("user_input"));
        }
    }
    step.target["selection"] = json!({"materials":materials, "summary":summary, "gaps":full.gaps});
    step.source_map = serde_json::to_value(source_map(materials.iter().map(|m| &m.source)))?;
    freeze_request(&mut step, llm, output_tokens)?;
    step.check_capacity(llm)?;
    Ok(step)
}

fn choose_blocks(materials: &[Material], budget: usize) -> Result<(Vec<bool>, u64), ReportError> {
    let mut by_path = BTreeMap::<_, Vec<_>>::new();
    for (index, material) in materials.iter().enumerate() {
        if material.text.len() <= budget {
            let bytes = source_bytes(material)?;
            if bytes <= budget {
                by_path
                    .entry(material.source.relative_path.as_deref())
                    .or_default()
                    .push((index, bytes + 1));
                continue;
            }
        }
        // A request that cannot carry the operator's supplement must not silently
        // generate a report using files alone. The full input remains frozen.
        if material.source.source_id == "user_input" {
            return Err(request_too_large());
        }
    }
    // Charge a comma with each block and credit the absent first comma once.
    let mut spare = budget + 1;
    let mut groups: Vec<_> = by_path
        .into_iter()
        .map(|(path, blocks)| {
            let minimum = blocks.iter().map(|&(_, cost)| cost).min().unwrap();
            (path.is_some(), minimum, blocks)
        })
        .collect();
    // A file's large first block must not consume space that could represent other files.
    // Reserve one affordable block per source, giving user input its original priority.
    groups.sort_unstable_by_key(|(file, minimum, blocks)| (*file, *minimum, blocks[0].0));
    groups.retain(|(_, minimum, _)| {
        if *minimum > spare {
            return false;
        }
        spare -= minimum;
        true
    });
    if groups.is_empty() {
        return Err(request_too_large());
    }
    let file_count = groups.iter().filter(|(file, _, _)| *file).count() as u64;
    groups.sort_unstable_by_key(|(_, _, blocks)| blocks[0].0);
    let mut included = vec![false; materials.len()];
    let mut later = Vec::new();
    for (_, minimum, mut blocks) in groups {
        let allowance = minimum + spare;
        // Prefer important blocks (for example totals) within this file's turn.
        // The stable sort preserves scan order among equally important blocks.
        blocks.sort_by_key(|&(index, _)| materials[index].priority);
        let first = blocks
            .iter()
            .position(|&(_, cost)| cost <= allowance)
            .unwrap();
        let (index, cost) = blocks.remove(first);
        included[index] = true;
        spare = allowance - cost;
        for (round, (index, cost)) in blocks.into_iter().enumerate() {
            later.push((round, cost, index));
        }
    }
    // Each remaining file gets one turn per round. A cheaper block wins a tight round.
    later.sort_unstable();
    for (_, cost, index) in later {
        if cost <= spare {
            included[index] = true;
            spare -= cost;
        }
    }
    Ok((included, file_count))
}

fn source_bytes(material: &Material) -> Result<usize, ReportError> {
    let fragment = canonical_json(&request_source(material, true))?;
    // The inner JSON already escaped control characters. Only its quotes and backslashes
    // expand when that fragment is embedded in the outer message's content string.
    let escapes = fragment
        .iter()
        .filter(|&&byte| matches!(byte, b'"' | b'\\'))
        .count();
    Ok(fragment.len() + escapes)
}
