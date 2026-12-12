//! Stable first-excerpt opportunities, followed by bounded depth rounds.
mod ranges;
mod types;
use daily_parsers::contract::{
    ContentUnitKind, ParsedContentAudit, SourceRangeUnit, MAX_AUDIT_BYTES, MAX_CONTENT_UNITS,
};
use ranges::full_unit_starts;
pub(super) use ranges::range_gaps;
pub(crate) use ranges::range_spans;
use std::collections::{BTreeMap, VecDeque};
pub(super) use types::ExcerptInput;
use types::{pieces, Piece, ROUND_TARGET};
pub(crate) use types::{ranges_for, AllocatedExcerpt, ExcerptBlock};

pub const EXCERPT_POLICY_VERSION: &str = "fair_semantic_v10";
const FIRST_TARGET: usize = 256;

fn priority(piece: &Piece) -> u8 {
    if piece.kind == ContentUnitKind::Total {
        return 0;
    }
    if daily_parsers::text::is_attention_fact(piece.text) {
        return 1;
    }
    // Complete table rows carry the relationship between fields and values.
    // Their priority must not depend on prose keywords in a particular file.
    let numeric = piece.text.chars().any(|c| c.is_ascii_digit());
    if piece.kind == ContentUnitKind::TableRow && numeric {
        return 3;
    }
    const QUALIFIERS: &[&str] = &[
        "不得",
        "除非",
        "仅当",
        "如果",
        "否则",
        "尚未",
        "不能",
        "不代表",
        "不等于",
        "不说明",
        "未经",
        "未确认",
        "待确认",
        "例外",
        "除外",
        "无效",
        "必须",
        "断言",
        "为空",
        "两行",
        "不可",
        "不再",
        "相对",
        "基准",
        "并行",
        "二选一",
        "都要",
        "assert",
        "must not",
        "does not prove",
        "unconfirmed",
    ];
    const MARKERS: &[&str] = &[
        "累计",
        "超过",
        "阈值",
        "统计",
        "生成时间",
        "成立日期",
        "成立时间",
        "社会信用代码",
        "编制单位",
        "报告时间",
        "实测",
        "共",
        "数量",
        "测试",
        "覆盖",
        "节点",
        "档位",
        "金额档",
        "通过",
        "例外",
        "除外",
        "不得",
        "threshold",
        ">=",
        "<=",
        "≥",
        "≤",
        "subtotal",
        "total",
        "count",
        "passed",
    ];
    if numeric && MARKERS.iter().any(|marker| piece.text.contains(marker)) {
        return 3;
    }
    if QUALIFIERS.iter().any(|word| piece.text.contains(word)) {
        return 4;
    }
    if piece.kind == ContentUnitKind::TableRow || numeric {
        5
    } else {
        6
    }
}

struct Block<'a> {
    context: Vec<&'a Piece<'a>>,
    facts: Vec<&'a Piece<'a>>,
    rank: u8,
}

impl Block<'_> {
    fn minimum_chars(&self) -> usize {
        let context = if self.context.first().is_some_and(|p| preview_heading(p)) {
            &self.context[1..]
        } else {
            &self.context
        };
        self.facts.iter().map(|piece| piece.chars).min().unwrap() + charged(context)
    }
}

fn bundles<'a>(
    item: &ExcerptInput,
    pieces: &'a [Piece<'a>],
    constrained: bool,
) -> VecDeque<Block<'a>> {
    let last_fact = pieces.iter().rposition(|p| p.kind.is_usable());
    let ordinary = matches!(item.extension, ".txt" | ".md");
    let first_fact = pieces.iter().position(|p| p.kind.is_usable());
    let middle_section = pieces
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| {
            pair[0].kind == ContentUnitKind::Heading
                && !pair[0].ranges.is_empty()
                && pair[1].kind.is_usable()
        })
        .map(|(i, _)| i + 1)
        .min_by_key(|&i| i.abs_diff(pieces.len() / 2));
    let windows = item
        .evidence_audit
        .as_ref()
        .and_then(|a| a.read_ranges.as_deref())
        .unwrap_or_default();
    let sampled = ordinary && windows.iter().any(|r| r.label.as_deref() == Some("tail"));
    let mut previous_window = None;
    let mut blocks: Vec<Block> = Vec::new();
    let mut context: Vec<&Piece> = Vec::new();
    let mut size = 0;
    let mut new_context = true;
    let mut section_rank = 6;
    let mut new_headers = false;
    let mut new_units = false;
    for (i, piece) in pieces.iter().enumerate() {
        if sampled {
            if let Some(range) = piece.ranges.first() {
                let window = windows.iter().position(|r| {
                    r.unit == SourceRangeUnit::Byte
                        && matches!(r.label.as_deref(), Some("head" | "middle" | "tail"))
                        && r.start <= range.start
                        && range.end <= r.end
                });
                if window != previous_window {
                    context.clear();
                    section_rank = 6;
                    new_context = true;
                    new_units = false;
                    new_headers = false;
                    previous_window = window;
                }
            }
        }
        if !piece.kind.is_usable() {
            if piece.kind == ContentUnitKind::Placeholder {
                continue;
            }
            if piece.kind == ContentUnitKind::Heading {
                let level = |p: &Piece| {
                    p.text
                        .bytes()
                        .take_while(|&b| b == b'#')
                        .count()
                        .clamp(1, 6)
                };
                context.retain(|p| {
                    ordinary
                        && p.kind == ContentUnitKind::Heading
                        && !preview_heading(p)
                        && level(p) < level(piece)
                });
                new_headers = false;
                new_units = false;
                // A qualification in a section heading applies to its facts.
                section_rank = if priority(piece) == 4 || context.iter().any(|p| priority(p) == 4) {
                    4
                } else {
                    6
                };
            } else if !new_headers && piece.kind == ContentUnitKind::TableHeader {
                context.retain(|p| {
                    p.kind == ContentUnitKind::Heading
                        || (p.kind == ContentUnitKind::Unit && new_units)
                });
                new_headers = true;
            } else if !new_units && piece.kind == ContentUnitKind::Unit {
                context.retain(|p| p.kind != ContentUnitKind::Unit);
                new_units = true;
            }
            context.push(piece);
            new_context = true;
            continue;
        }
        let table = matches!(
            piece.kind,
            ContentUnitKind::TableRow | ContentUnitKind::Total
        );
        if !table && context.iter().any(|p| p.kind != ContentUnitKind::Heading) {
            context.retain(|p| p.kind == ContentUnitKind::Heading);
            new_context = true;
        }
        new_headers = false;
        new_units = false;
        let mut rank = priority(piece).min(section_rank);
        if constrained
            && (Some(i) == last_fact
                || ordinary && (Some(i) == first_fact || Some(i) == middle_section))
        {
            rank = rank.min(2);
        }
        let cost = piece.chars + 1;
        let target = if blocks.len() < 2 {
            FIRST_TARGET
        } else {
            ROUND_TARGET
        };
        // Text-parser table groups already include their own exact unit and columns.
        // Keep each independently citable when a following page changes the scale.
        let plain_table = ordinary && piece.kind == ContentUnitKind::TableRow;
        if new_context
            || plain_table
            || size + cost > target
            || blocks.last().is_none_or(|block| block.rank != rank)
        {
            size = charged(&context);
            blocks.push(Block {
                context: context.clone(),
                facts: vec![],
                rank,
            });
        }
        new_context = plain_table;
        size += cost;
        blocks.last_mut().unwrap().facts.push(piece);
    }
    if !constrained {
        return blocks.into();
    }
    blocks.sort_by_key(|block| block.rank);
    let depth = blocks.split_off(blocks.partition_point(|b| b.rank <= 4));
    let mut qualifiers: VecDeque<_> = blocks
        .split_off(blocks.partition_point(|b| b.rank < 4))
        .into();
    let mut quantitative: VecDeque<_> = blocks
        .split_off(blocks.partition_point(|b| b.rank < 3))
        .into();
    while !quantitative.is_empty() || !qualifiers.is_empty() {
        blocks.extend(quantitative.pop_front());
        blocks.extend(qualifiers.pop_front());
    }
    blocks.extend(depth);
    blocks.into()
}

fn preview_heading(piece: &Piece) -> bool {
    piece.kind == ContentUnitKind::Heading
        && piece.ranges.is_empty()
        && ["CSV preview\n", "Text preview\n", "Log tail preview\n"]
            .iter()
            .any(|prefix| piece.text.starts_with(prefix))
}

fn charged(pieces: &[&Piece]) -> usize {
    pieces.iter().map(|p| p.chars + 1).sum()
}

fn empty_audit(original: &ParsedContentAudit) -> ParsedContentAudit {
    ParsedContentAudit {
        version: original.version,
        archive: original.archive,
        encoding: original.encoding.clone(),
        detected_format: original.detected_format.clone(),
        read_ranges: original.read_ranges.clone(),
        content_units: original.content_units.as_ref().map(|_| Vec::new()),
        usable_chars: Some(0),
    }
}

struct Selection {
    excerpt: AllocatedExcerpt,
    context: Vec<(usize, usize)>,
    unit_count: usize,
    audit_bytes: Option<usize>,
    omitted: bool,
}

impl Selection {
    fn new(item: &ExcerptInput) -> Self {
        let audit = item.evidence_audit.map(empty_audit);
        let audit_bytes = audit.as_ref().and_then(|audit| {
            audit.content_units.as_ref()?;
            Some(serde_json::to_vec(audit).expect("serializable audit").len())
        });
        Self {
            excerpt: AllocatedExcerpt {
                audit,
                ..Default::default()
            },
            context: Vec::new(),
            unit_count: 0,
            audit_bytes,
            omitted: false,
        }
    }

    // Repeated ranges after splitting or reattaching context count toward the wire limit.
    fn append(&mut self, context: &[&Piece], facts: &[&Piece], reuse: usize, cost: usize) -> bool {
        let new_context = &context[reuse..];
        let pieces = || new_context.iter().chain(facts);
        if let Some(audit) = &mut self.excerpt.audit {
            let previous = audit.usable_chars.unwrap_or(0);
            let usable = previous + facts.iter().map(|p| p.chars as u64).sum::<u64>();
            if let Some(mut bytes) = self.audit_bytes {
                bytes += usable.to_string().len() - previous.to_string().len();
                let mut through = self.excerpt.chars as u64;
                let mut mapped = Vec::with_capacity(new_context.len() + facts.len());
                for (offset, piece) in pieces().enumerate() {
                    let index = self.unit_count + offset;
                    let separator = usize::from(index != 0);
                    let unit = piece.mapped(index + 1, through + separator as u64);
                    bytes +=
                        separator + serde_json::to_vec(&unit).expect("serializable unit").len();
                    if bytes > MAX_AUDIT_BYTES {
                        return false;
                    }
                    through = unit.text_end;
                    mapped.push(unit);
                }
                audit.content_units.as_mut().unwrap().extend(mapped);
                self.audit_bytes = Some(bytes);
            }
            audit.usable_chars = Some(usable);
        }

        for piece in pieces() {
            if !self.excerpt.text.is_empty() {
                self.excerpt.text.push('\n');
            }
            self.excerpt.text.push_str(piece.text);
        }
        self.excerpt.chars += cost;
        self.context.truncate(reuse);
        if self.audit_bytes.is_some() {
            self.excerpt.blocks.push(ExcerptBlock {
                end: self.unit_count + new_context.len() + facts.len(),
                inherited: self.context.iter().map(|&(_, index)| index).collect(),
            });
        }
        self.context.extend(
            new_context
                .iter()
                .enumerate()
                .map(|(offset, piece)| (piece.source_index, self.unit_count + offset)),
        );
        self.unit_count += new_context.len() + facts.len();
        true
    }

    fn common_context(&self, context: &[&Piece]) -> usize {
        self.context
            .iter()
            .zip(context)
            .take_while(|((index, _), piece)| *index == piece.source_index)
            .count()
    }

    // A rejected first-round fact can compete again in the unrestricted rounds.
    fn take(
        &mut self,
        pending: &mut VecDeque<Block<'_>>,
        budget: usize,
        defer: bool,
    ) -> Option<usize> {
        let mut skipped = VecDeque::new();
        let mut used = None;
        while let Some(block) = pending.pop_front() {
            let facts_cost = charged(&block.facts);
            let mut context = block.context.as_slice();
            let mut reuse = self.common_context(context);
            let first = usize::from(self.unit_count == 0);
            let fits = |context: &[&Piece], reuse: usize| {
                facts_cost + charged(&context[reuse..]) <= budget.saturating_add(first)
                    && self.unit_count + block.facts.len() + context.len() - reuse
                        <= MAX_CONTENT_UNITS
            };
            if !fits(context, reuse) && context.first().is_some_and(|p| preview_heading(p)) {
                context = &context[1..];
                reuse = self.common_context(context);
            }
            let cost = facts_cost + charged(&context[reuse..]) - first;
            if fits(context, reuse) && self.append(context, &block.facts, reuse, cost) {
                self.omitted |= context.len() < block.context.len();
                used = Some(cost);
                break;
            }
            if block.facts.len() > 1 {
                for fact in block.facts.into_iter().rev() {
                    pending.push_front(Block {
                        context: block.context.clone(),
                        facts: vec![fact],
                        rank: block.rank,
                    });
                }
            } else if defer {
                skipped.push_back(block);
            } else {
                self.omitted = true;
            }
        }
        if !skipped.is_empty() {
            skipped.append(pending);
            *pending = skipped;
        }
        used
    }
}

pub(super) fn allocate_excerpts(
    evidence: &[ExcerptInput],
    budget: usize,
    priority_paths: &[String],
) -> Vec<AllocatedExcerpt> {
    if evidence
        .iter()
        .map(|item| item.content_chars)
        .sum::<usize>()
        <= budget
    {
        return evidence.iter().map(full_excerpt).collect();
    }
    let mut groups: BTreeMap<&str, Vec<(usize, usize)>> = BTreeMap::new();
    let parts: Vec<_> = evidence.iter().map(|item| pieces(item, true)).collect();
    let mut allocations: Vec<_> = evidence
        .iter()
        .zip(&parts)
        .enumerate()
        .map(|(index, (item, parts))| {
            let pending = bundles(item, parts, true);
            if let Some(minimum) = pending.iter().map(Block::minimum_chars).min() {
                groups
                    .entry(item.extension)
                    .or_default()
                    .push((index, minimum));
            }
            (pending, Selection::new(item))
        })
        .collect();
    for group in groups.values_mut() {
        group.sort_by_key(|&(i, _)| (&evidence[i].relative_path, &evidence[i].file_identity));
    }
    let order: Vec<_> = (0..groups.values().map(Vec::len).max().unwrap_or(0))
        .flat_map(|round| {
            groups
                .values()
                .filter_map(move |group| group.get(round))
                .copied()
        })
        .collect();

    // Reserve one complete fact per feasible file, then give each file a fair share.
    let mut first = order.clone();
    let mut reserved: usize = first.iter().map(|&(_, size)| size).sum();
    if reserved > budget {
        first.sort_by_key(|&(_, size)| size);
        reserved = 0;
        first.retain(|&(_, size)| {
            if size > budget - reserved {
                return false;
            }
            reserved += size;
            true
        });
    }
    let mut remaining = budget;
    let fair_share = budget.checked_div(first.len()).unwrap_or(0);
    for (index, minimum) in first {
        reserved -= minimum;
        let allowance = (remaining - reserved).min(fair_share.max(minimum));
        let (pending, selection) = &mut allocations[index];
        remaining -= selection.take(pending, allowance, true).unwrap_or(0);
    }

    let preferred: Vec<_> = order
        .iter()
        .copied()
        .filter(|&(i, _)| {
            priority_paths
                .binary_search_by(|path| path.as_str().cmp(evidence[i].relative_path))
                .is_ok()
        })
        .collect();
    for group in [&preferred, &order] {
        while remaining != 0 {
            let mut active: Vec<_> = group
                .iter()
                .filter(|&&(i, _)| allocations[i].1.unit_count < MAX_CONTENT_UNITS)
                .filter_map(|&(i, _)| Some((allocations[i].0.front()?.rank, i)))
                .collect();
            if active.is_empty() {
                break;
            }
            active.sort_by_key(|&(rank, _)| rank);
            for (_, i) in active {
                if remaining == 0 {
                    break;
                }
                let (pending, selection) = &mut allocations[i];
                remaining -= selection.take(pending, remaining, false).unwrap_or(0);
            }
        }
    }
    allocations
        .into_iter()
        .zip(evidence)
        .map(|((pending, selected), item)| {
            let truncated = selected.omitted
                || !pending.is_empty()
                || selected.excerpt.chars < item.content_chars;
            selected.excerpt.finish(item, truncated)
        })
        .collect()
}

fn full_excerpt(item: &ExcerptInput) -> AllocatedExcerpt {
    let pieces = pieces(item, false);
    let blocks = bundles(item, &pieces, false);
    if blocks.is_empty() {
        return AllocatedExcerpt {
            audit: item.evidence_audit.map(empty_audit),
            ..Default::default()
        }
        .finish(item, item.content_chars != 0);
    }
    let mut excerpt = AllocatedExcerpt {
        text: item.content.to_owned(),
        chars: item.content_chars,
        audit: item.evidence_audit.cloned(),
        ..Default::default()
    };
    if let Some(audit) = excerpt.audit.as_mut().filter(|a| a.content_units.is_some()) {
        let starts = full_unit_starts(audit, &pieces, item.extension.eq_ignore_ascii_case(".csv"));
        let mut begin = 0;
        for block in blocks {
            // Split oversized facts into separately citable sentences.
            let last = block.facts.last().unwrap().source_index;
            for end in starts[last] + 1..=starts[last + 1] {
                excerpt.blocks.push(ExcerptBlock {
                    end,
                    inherited: block
                        .context
                        .iter()
                        .map(|p| starts[p.source_index])
                        .filter(|&i| i < begin)
                        .collect(),
                });
                begin = end;
            }
        }
        // Trailing structural units or placeholders belong to the final block.
        excerpt.blocks.last_mut().unwrap().end = audit.content_units.as_ref().unwrap().len();
    }
    excerpt.finish(item, false)
}
