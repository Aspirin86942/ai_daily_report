use crate::contract::MAX_RANGE_LABEL_CHARS;
use crate::office::parts::{self, attr_value, unescape_text};
use office_oxide::docx::{BlockElement, DocxDocument};
use quick_xml::events::Event;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek};
use std::time::Instant;

const MAX_CAPTION_DEPTH: usize = 128;

#[derive(Clone)]
pub(super) struct Caption {
    pub text: String,
    pub paragraph: Option<u64>,
}

enum Block {
    Paragraph(Option<Caption>),
    Table(Option<String>),
}

// 正在读取的段落只跟踪 SEQ 标志，表格只接受自身的 tblCaption。
enum OpenBlock {
    Paragraph { marked: bool },
    Table { native: Option<String> },
}

#[derive(Default)]
struct ParagraphText {
    visible: String,
    field: String,
}

impl ParagraphText {
    fn push(&mut self, stack: &[Vec<u8>], event: Event<'_>) -> Option<()> {
        let out = match stack.last()?.as_slice() {
            b"t" => &mut self.visible,
            b"instrText" => &mut self.field,
            _ => return Some(()),
        };
        if out.len() < MAX_RANGE_LABEL_CHARS * char::MAX.len_utf8()
            && !stack
                .iter()
                .any(|s| matches!(s.as_slice(), b"del" | b"drawing" | b"txbxContent"))
        {
            out.extend(
                unescape_text(event)
                    .ok()?
                    .chars()
                    .take(MAX_RANGE_LABEL_CHARS + 1),
            );
        }
        Some(())
    }

    fn caption(&self, styled: bool, marked: bool, number: u64) -> Option<Caption> {
        let text = self.visible.trim();
        if text.is_empty() || text.chars().count() > MAX_RANGE_LABEL_CHARS {
            return None;
        }
        let styled =
            styled && !text.starts_with('图') && !text.to_ascii_lowercase().starts_with("figure");
        (styled || marked || table_field(&self.field)).then(|| Caption {
            text: text.to_owned(),
            paragraph: Some(number),
        })
    }
}

fn caption_style(doc: &DocxDocument, index: usize) -> bool {
    let Some(BlockElement::Paragraph(p)) = doc.body.elements.get(index) else {
        return false;
    };
    let mut id = p.properties.as_ref().and_then(|p| p.style_id.as_deref());
    let is_caption = |s: &str| {
        s.eq_ignore_ascii_case("caption")
            || s.eq_ignore_ascii_case("table caption")
            || matches!(s, "题注" | "表格题注" | "表题")
    };
    for _ in 0..16 {
        let Some(style_id) = id else {
            break;
        };
        if is_caption(style_id) {
            return true;
        }
        let style = doc.styles.as_ref().and_then(|s| s.styles.get(style_id));
        if style
            .and_then(|s| s.name.as_deref())
            .is_some_and(is_caption)
        {
            return true;
        }
        id = style.and_then(|s| s.based_on.as_deref());
    }
    false
}

fn table_field(s: &str) -> bool {
    let mut words = s.split_whitespace();
    words.next().is_some_and(|w| w.eq_ignore_ascii_case("SEQ"))
        && words.next().is_some_and(|w| {
            matches!(w.trim_matches('"'), "表" | "表格")
                || w.trim_matches('"').eq_ignore_ascii_case("table")
        })
}

// Only a standalone decimal ordinal can disambiguate a caption between tables.
// A chapter/section number belongs to the document's numbering scheme.
fn global_table_number(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("table")
        .or_else(|| lower.strip_prefix('表'))?
        .trim_start();
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (number, tail) = rest.split_at(digits);
    if !tail.is_empty() {
        let title = tail
            .strip_prefix([':', '：'])
            .or_else(|| tail.strip_prefix(char::is_whitespace))?
            .trim_start();
        if title.starts_with(|c: char| c.is_numeric() || "-‐‑–—－.．·/、".contains(c)) {
            return None;
        }
    }
    number.parse().ok()
}

// Match the same top-level block sequence as office_oxide. Ambiguous adjacency and
// a different block sequence cannot supply an attributed table caption.
pub(super) fn read<R: Read + Seek>(
    main: &str,
    doc: &DocxDocument,
    mut parts: parts::IndexedParts<'_, R>,
) -> Option<(BTreeMap<usize, Caption>, bool)> {
    let xml = parts.complete(main, 8 * 1024 * 1024)?;
    let mut reader = quick_xml::Reader::from_reader(xml.as_slice());
    reader.config_mut().trim_text(false);
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut blocks = Vec::new();
    let mut paragraph_number = 0;
    let mut text = ParagraphText::default();
    let mut open = None;
    loop {
        if Instant::now() >= parts.budget.deadline {
            return None;
        }
        match reader.read_event().ok()? {
            ev @ (Event::Start(_) | Event::Empty(_)) => {
                let empty = matches!(ev, Event::Empty(_));
                let (Event::Start(e) | Event::Empty(e)) = ev else {
                    unreachable!()
                };
                let tag = e.local_name();
                let tag = tag.as_ref();
                if stack.len() >= MAX_CAPTION_DEPTH {
                    return None;
                }
                match &mut open {
                    None if !empty
                        && matches!(tag, b"p" | b"tbl")
                        && stack.iter().any(|v| v == b"body") =>
                    {
                        let block = if tag == b"p" {
                            // 复用字符串容量，但字段、可见文字和标志都不能跨段落。
                            text.visible.clear();
                            text.field.clear();
                            OpenBlock::Paragraph { marked: false }
                        } else {
                            OpenBlock::Table { native: None }
                        };
                        open = Some((stack.len(), block));
                    }
                    Some((depth, OpenBlock::Table { native }))
                        if tag == b"tblCaption"
                            && stack.len() == *depth + 2
                            && stack.last().is_some_and(|s| s == b"tblPr") =>
                    {
                        *native = attr_value(&e, b"val").ok()?.filter(|s| {
                            !s.trim().is_empty() && s.chars().count() <= MAX_RANGE_LABEL_CHARS
                        });
                    }
                    Some((_, OpenBlock::Paragraph { marked })) if tag == b"fldSimple" => {
                        *marked |= attr_value(&e, b"instr")
                            .ok()?
                            .is_some_and(|s| table_field(&s));
                    }
                    _ => {}
                }
                if !empty {
                    stack.push(tag.to_vec());
                }
            }
            ev @ (Event::Text(_) | Event::GeneralRef(_) | Event::CData(_))
                if matches!(open, Some((_, OpenBlock::Paragraph { .. }))) =>
            {
                text.push(&stack, ev)?;
            }
            Event::End(_) => {
                stack.pop()?;
                let Some((_, block)) = open.take_if(|(depth, _)| *depth == stack.len()) else {
                    continue;
                };
                let expected = doc.body.elements.get(blocks.len())?;
                let block = match (block, expected) {
                    (OpenBlock::Paragraph { marked }, BlockElement::Paragraph(_)) => {
                        paragraph_number += 1;
                        Block::Paragraph(text.caption(
                            caption_style(doc, blocks.len()),
                            marked,
                            paragraph_number,
                        ))
                    }
                    (OpenBlock::Paragraph { .. }, _) | (_, BlockElement::Paragraph(_)) => {
                        return None
                    }
                    (OpenBlock::Table { native }, _) => Block::Table(native),
                };
                blocks.push(block);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if blocks.len() != doc.body.elements.len() {
        return None;
    }
    Some(link_captions(&blocks))
}

// 对齐完整块序列后再关联。表格自带标题优先，相邻段落有歧义时保留独立来源。
fn link_captions(blocks: &[Block]) -> (BTreeMap<usize, Caption>, bool) {
    let mut captions = BTreeMap::new();
    let mut number = 0;
    for (index, block) in blocks.iter().enumerate() {
        let Block::Table(intrinsic) = block else {
            continue;
        };
        number += 1;
        if let Some(title) = intrinsic {
            captions.insert(
                number,
                Caption {
                    text: title.clone(),
                    paragraph: None,
                },
            );
            continue;
        }
        let mut candidates = [index.checked_sub(1), Some(index + 1)]
            .into_iter()
            .flatten()
            .filter_map(|i| {
                let Block::Paragraph(Some(caption)) = blocks.get(i)? else {
                    return None;
                };
                let shared = i
                    .checked_sub(1)
                    .and_then(|n| blocks.get(n))
                    .is_some_and(|b| matches!(b, Block::Table(_)))
                    && blocks
                        .get(i + 1)
                        .is_some_and(|b| matches!(b, Block::Table(_)));
                (!shared || global_table_number(&caption.text) == Some(number)).then_some(caption)
            });
        if let (Some(caption), None) = (candidates.next(), candidates.next()) {
            captions.insert(number, caption.clone());
        }
    }
    let linked: BTreeSet<_> = captions.values().filter_map(|c| c.paragraph).collect();
    let ambiguous = blocks.windows(3).any(|w| {
        matches!(w,
        [Block::Table(_), Block::Paragraph(Some(c)), Block::Table(_)]
            if c.paragraph.is_some_and(|n| !linked.contains(&n)))
    });
    (captions, ambiguous)
}
