use crate::{
    reports::{
        environment,
        personal::{
            bounded_body, compile_template, EvidenceAttachment, ItemKind, PersonalItem, Selection,
            MAX_BODY_CHARS, MAX_SUMMARY_CHARS_EXTENDED,
        },
    },
    ReportError,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalPrompts {
    pub summary: String,
    pub compaction: String,
    // 旧 v7 输入与 v8 计划不包含此字段，回放时必须仍按 1,500 字渲染并预留附件空间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_max_chars: Option<usize>,
}

impl PersonalPrompts {
    pub(crate) fn body_limit(&self) -> Option<usize> {
        match self.body_max_chars {
            None => Some(MAX_SUMMARY_CHARS_EXTENDED),
            Some(MAX_BODY_CHARS) => Some(MAX_BODY_CHARS),
            _ => None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublicationRules {
    pub prompts: PersonalPrompts,
    pub template: String,
    pub evidence_link: String,
    pub labels: BTreeMap<String, String>,
    pub max_chars: usize,
}

impl PublicationRules {
    pub(super) fn valid_for(&self, date: &str, selection: &Selection) -> bool {
        self.prompts.body_limit() == Some(self.max_chars)
            && !self.prompts.summary.trim().is_empty()
            && !self.prompts.compaction.trim().is_empty()
            && !self.template.trim().is_empty()
            && EvidenceAttachment::is_valid_link(&self.evidence_link, date)
            && selection
                .materials
                .iter()
                .all(|material| self.labels.contains_key(&material.source.source_id))
    }

    fn measure_with<'a>(
        &'a self,
        template: minijinja::Template<'a, 'a>,
    ) -> impl Fn(&[PersonalItem]) -> Result<usize, ReportError> + 'a {
        // 同一稿件每次试排使用相同的完整引用表，避免为每个事项重新构造所有标签。
        let labels =
            minijinja::Value::from_pairs(self.labels.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        move |items| {
            bounded_body(&template, items, &labels, &self.evidence_link, false)
                .map(|body| body.chars().count())
        }
    }

    pub(super) fn body_chars(&self, items: &[PersonalItem]) -> Result<usize, ReportError> {
        let env = environment();
        let measure = self.measure_with(compile_template(&env, &self.template)?);
        measure(items)
    }

    pub(super) fn fit_items(
        &self,
        items: &mut Vec<PersonalItem>,
        priority: impl Fn(&PersonalItem) -> u8,
    ) -> Result<bool, ReportError> {
        let env = environment();
        let measure = self.measure_with(compile_template(&env, &self.template)?);
        let mut order: Vec<_> = items
            .iter()
            .enumerate()
            .map(|(index, item)| (item.kind != ItemKind::NextStep, priority(item), index))
            .collect();
        order.sort_unstable();
        let mut keep = vec![false; items.len()];
        let mut remaining = self.max_chars;
        let mut skipped = None;
        for (optional, rank, index) in order {
            if skipped.is_some_and(|best| best != rank) {
                break;
            }
            let cost = measure(std::slice::from_ref(&items[index]))?;
            if let Some(rest) = remaining.checked_sub(cost) {
                remaining = rest;
                keep[index] = true;
            } else if !optional {
                return Ok(false);
            } else if remaining == self.max_chars {
                skipped = Some(rank);
            } else {
                break;
            }
        }
        let mut keep = keep.into_iter();
        items.retain(|_| keep.next().unwrap());
        Ok(!items.is_empty() && measure(items)? <= self.max_chars)
    }
}

fn retains_source_subset(kept: &[String], prior: &[String]) -> bool {
    if kept.is_empty() || kept.len() > prior.len() {
        return false;
    }
    let mut prior_iter = prior.iter();
    kept.iter()
        .all(|id| prior_iter.any(|candidate| candidate == id))
}

pub(super) fn keeps_content(item: &PersonalItem, prior: &PersonalItem) -> bool {
    retains_source_subset(&item.source_ids, &prior.source_ids)
        && item.title.trim() == prior.title.trim()
        && assertions(&item.text) == assertions(&prior.text)
}

fn assertions(text: &str) -> Vec<&str> {
    let mut assertions: Vec<_> = text
        .split_inclusive(['。', '！', '？', '\n'])
        .map(str::trim)
        .map(|sentence| {
            [
                "总体而言，",
                "综合来看，",
                "具体来说，",
                "如前所述，",
                "简言之，",
            ]
            .iter()
            .find_map(|prefix| sentence.strip_prefix(prefix))
            .unwrap_or(sentence)
            .trim()
        })
        .filter(|sentence| !sentence.is_empty())
        .collect();
    // Separated repetitions can belong to different conditions.
    assertions.dedup();
    assertions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::personal::{StatementKind, SCAN_TEMPLATE_V7};

    #[test]
    fn many_labels_keep_the_same_body_limit_citations_and_next_step() {
        let rules = PublicationRules {
            prompts: PersonalPrompts {
                summary: "summary".into(),
                compaction: "compact".into(),
                body_max_chars: Some(MAX_BODY_CHARS),
            },
            template: SCAN_TEMPLATE_V7.into(),
            evidence_link: "evidence.md".into(),
            labels: (0..8_000)
                .map(|i| (format!("src_{i}"), format!("S{i:03}")))
                .collect(),
            max_chars: MAX_BODY_CHARS,
        };
        let mut items: Vec<_> = (0..450)
            .map(|i| PersonalItem {
                kind: if i == 449 {
                    ItemKind::NextStep
                } else {
                    ItemKind::Progress
                },
                statement_kind: StatementKind::Observed,
                title: format!("事项{i}"),
                text: "应付金额 < 100 元，待复核。".into(),
                source_ids: vec![format!("src_{}", i % 80)],
            })
            .collect();
        let started = std::time::Instant::now();
        assert!(rules.fit_items(&mut items, |_| 2).unwrap());
        eprintln!(
            "fit {} labels: {:?}, kept {}",
            rules.labels.len(),
            started.elapsed(),
            items.len()
        );
        assert_eq!(items.len(), 304);
        for (item, n) in items.iter().zip((0..303).chain([449])) {
            assert_eq!(item.title, format!("事项{n}"));
        }
        assert!(rules.body_chars(&items).unwrap() <= MAX_BODY_CHARS);
        let mut invalid = items.remove(0);
        invalid.source_ids = vec!["unknown".into()];
        assert_eq!(
            rules.body_chars(&[invalid]).unwrap_err().code,
            "PERSONAL_REPORT_INVALID"
        );
    }
}
