use crate::contract::{
    AuditTextBuilder, ContentUnitKind, SourceRange, SourceRangeUnit, MAX_RANGE_LABEL_CHARS,
};
use crate::office::parts::{self, attr_value, unescape_text};
use office_oxide::core::opc::PartName;
use office_oxide::core::relationships::{rel_types, Relationships, TargetMode};
use office_oxide::pptx::{GraphicContent, Shape};
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use std::collections::BTreeMap;
use std::io::{Read, Seek};
use std::time::Instant;

const CHART: &[u8] = b"http://schemas.openxmlformats.org/drawingml/2006/chart";
const DRAWING: &[u8] = b"http://schemas.openxmlformats.org/drawingml/2006/main";
const SLIDE: &[u8] = b"http://schemas.openxmlformats.org/presentationml/2006/main";
const LINK: &[u8] = b"http://schemas.openxmlformats.org/officeDocument/2006/relationships";

const CHART_ROLES: &[(&str, &str)] = &[
    ("cat", "类别"),
    ("xVal", "X"),
    ("val", "缓存值"),
    ("yVal", "Y"),
    ("bubbleSize", "气泡大小"),
];

pub(super) fn may_have_chart(shapes: &[Shape]) -> bool {
    shapes.iter().any(|s| match s {
        Shape::Group(group) => may_have_chart(&group.children),
        Shape::GraphicFrame(frame) => matches!(frame.content, GraphicContent::Unknown),
        _ => false,
    })
}

pub(super) struct SlideCharts<'a, R> {
    parts: parts::IndexedParts<'a, R>,
    presentation: PartName,
    links: Relationships,
}

fn target(links: &Relationships, id: &str, kind: &str, source: &PartName) -> Option<PartName> {
    let rel = links.get_by_id(id)?;
    if rel.target_mode != TargetMode::Internal
        || rel.rel_type != kind
        || rel.target.contains(':')
        || rel.target.starts_with("//")
    {
        return None;
    }
    links.resolve_target(id, source).ok()
}

impl<'a, R: Read + Seek> SlideCharts<'a, R> {
    pub fn open(presentation: PartName, mut parts: parts::IndexedParts<'a, R>) -> Option<Self> {
        let xml = parts.complete(&presentation.rels_path(), 1024 * 1024)?;
        let links = Relationships::parse(&xml).ok()?;
        Some(Self {
            parts,
            presentation,
            links,
        })
    }

    pub fn append(
        &mut self,
        slide_id: &str,
        number: u64,
        out: &mut AuditTextBuilder,
    ) -> Option<bool> {
        let slide = target(&self.links, slide_id, rel_types::SLIDE, &self.presentation)?;
        let xml = self.parts.complete(slide.as_str(), 4 * 1024 * 1024)?;
        let refs = chart_frames(&xml, self.parts.budget.deadline)?;
        if refs.is_empty() {
            return Some(false);
        }
        let xml = self.parts.complete(&slide.rels_path(), 1024 * 1024)?;
        let links = Relationships::parse(&xml).ok()?;
        let mut limited = false;
        for (frame, id) in refs {
            let Some(part) = target(&links, &id, rel_types::CHART, &slide) else {
                limited = true;
                continue;
            };
            let Some(data) = self.parts.complete(part.as_str(), 4 * 1024 * 1024) else {
                limited = true;
                continue;
            };
            let label = format!("{}#{} → {}", slide.as_str(), frame, part.as_str());
            if label.chars().count() > MAX_RANGE_LABEL_CHARS {
                limited = true;
                continue;
            }
            let range = SourceRange::new(SourceRangeUnit::Slide, number, number + 1, Some(label));
            out.read(range.clone());
            limited |= render_chart(&data, self.parts.budget.deadline, out, &range).unwrap_or(true);
        }
        Some(limited)
    }
}

// Follow only the chart in a slide graphic frame (including nested shape groups).
fn chart_frames(xml: &[u8], deadline: Instant) -> Option<Vec<(String, String)>> {
    let mut reader = quick_xml::NsReader::from_reader(xml);
    reader.config_mut().expand_empty_elements = true;
    let mut result = Vec::new();
    let mut in_tree = false;
    let mut frame = None;
    let mut chart_data = false;
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        let (ns, event) = reader.read_resolved_event().ok()?;
        let namespace = match ns {
            ResolveResult::Bound(s) => s.0,
            _ => b"",
        };
        match event {
            Event::Start(e) => match (namespace, e.local_name().as_ref()) {
                (SLIDE, b"spTree") => in_tree = true,
                (SLIDE, b"graphicFrame") if in_tree => frame = Some(String::new()),
                (SLIDE, b"cNvPr") if frame.is_some() => frame = attr_value(&e, b"id").ok()?,
                (DRAWING, b"graphicData") if frame.is_some() => {
                    chart_data = attr_value(&e, b"uri")
                        .ok()?
                        .is_some_and(|s| s.as_bytes() == CHART)
                }
                (CHART, b"chart") if chart_data => {
                    for a in e.attributes() {
                        let a = a.ok()?;
                        let (ns, name) = reader.resolver().resolve_attribute(a.key);
                        if name.as_ref() == b"id"
                            && matches!(ns, ResolveResult::Bound(s) if s.as_ref() == LINK)
                        {
                            let id = a
                                .decoded_and_normalized_value(
                                    quick_xml::XmlVersion::Implicit1_0,
                                    e.decoder(),
                                )
                                .ok()?;
                            result.push((frame.as_ref()?.clone(), id.into_owned()));
                        }
                    }
                }
                _ => {}
            },
            Event::End(e) => match (namespace, e.local_name().as_ref()) {
                (DRAWING, b"graphicData") => chart_data = false,
                (SLIDE, b"graphicFrame") => frame = None,
                (SLIDE, b"spTree") => in_tree = false,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    Some(result)
}

#[derive(Default)]
struct ChartValue {
    raw: String,
    format: Option<String>,
}

#[derive(Default)]
struct Series {
    name: String,
    formats: BTreeMap<&'static str, String>,
    points: BTreeMap<u32, BTreeMap<&'static str, ChartValue>>,
}

// Only the fixed-decimal percentage subset is presented as a display value.
// Scale the original decimal text exactly and round ties away from zero.
fn simple_percentage(raw: &str, format: &str) -> Option<String> {
    let places = match format.strip_suffix('%')? {
        "0" => 0,
        pattern => {
            let decimals = pattern.strip_prefix("0.")?;
            if decimals.is_empty() || decimals.len() > 9 || !decimals.bytes().all(|b| b == b'0') {
                return None;
            }
            decimals.len()
        }
    };
    let raw = raw.trim();
    let (mantissa, exponent) = if let Some((value, exp)) = raw.split_once(['e', 'E']) {
        (value, exp.parse::<i32>().ok()?)
    } else {
        (raw, 0)
    };
    let negative = mantissa.starts_with('-');
    let unsigned = mantissa.strip_prefix(['-', '+']).unwrap_or(mantissa);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let coefficient = whole
        .bytes()
        .chain(fraction.bytes())
        .try_fold(0u128, |n, b| {
            n.checked_mul(10)?
                .checked_add(u128::from(char::from(b).to_digit(10)?))
        })?;
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let shift = exponent
        .checked_add(places as i32 + 2)?
        .checked_sub(i32::try_from(fraction.len()).ok()?)?;
    let scale = 10u128.checked_pow(shift.unsigned_abs())?;
    let rounded = if shift < 0 {
        coefficient / scale + u128::from(coefficient % scale >= scale / 2)
    } else {
        coefficient.checked_mul(scale)?
    };
    let sign = if negative && coefficient != 0 {
        "-"
    } else {
        ""
    };
    let scale = 10u128.pow(places as u32);
    Some(if places == 0 {
        format!("{sign}{rounded}%")
    } else {
        format!("{sign}{}.{:0places$}%", rounded / scale, rounded % scale)
    })
}

impl Series {
    fn append_point(
        &mut self,
        role: &'static str,
        index: Option<u32>,
        value: &str,
        format: Option<String>,
    ) -> bool {
        let Some(index) = index else { return false };
        // 上限约束不同点位的数量。达到上限仍须补全已有点的值、类别和多级标签。
        if self.points.len() >= 4096 && !self.points.contains_key(&index) {
            return false;
        }
        let field = self
            .points
            .entry(index)
            .or_default()
            .entry(role)
            .or_default();
        if !field.raw.is_empty() {
            field.raw.push_str(" / ");
        }
        field.raw.push_str(value);
        field.format = format;
        true
    }

    fn emit(
        &self,
        plot: &str,
        ordinal: usize,
        out: &mut AuditTextBuilder,
        range: &SourceRange,
    ) -> bool {
        let prefix = if self.name.is_empty() {
            format!("图表 {plot}，系列 {ordinal}")
        } else {
            format!("图表 {plot}，系列 {}", self.name)
        };
        if self.points.is_empty() {
            out.push(&prefix, ContentUnitKind::Slide, vec![range.clone()]);
            return true;
        }
        let mut limited = false;
        for (index, fields) in &self.points {
            let mut line = format!("{prefix}，点 {index}");
            for &(key, label) in CHART_ROLES {
                if let Some(v) = fields.get(key) {
                    line.push_str(&format!("，{label} {}", v.raw));
                    let cached_format = self.formats.get(key);
                    if let Some(format) = cached_format {
                        line.push_str(&format!("，缓存格式码 {format}"));
                    }
                    if let Some(format) = v.format.as_ref().filter(|f| Some(*f) != cached_format) {
                        line.push_str(&format!("，数据点格式码 {format}"));
                    }
                    if let Some(display) = v
                        .format
                        .as_ref()
                        .or(cached_format)
                        .and_then(|f| simple_percentage(&v.raw, f))
                    {
                        line.push_str(&format!("，按格式码显示值 {display}"));
                    }
                }
            }
            if !out.push(&line, ContentUnitKind::Slide, vec![range.clone()]) {
                limited = true;
                break;
            }
        }
        limited
    }
}

enum SeriesElement<'a> {
    End(&'a str),
    Name,
    Format(&'static str),
    Point(&'static str),
}

// 只接受图表系列下明确支持的缓存路径，避免把公式、坐标轴和数据标签当成实际数据。
fn series_element(path: &[String]) -> Option<SeriesElement<'_>> {
    let [space, chart, area, plot, ser, tail @ ..] = path else {
        return None;
    };
    if space != "chartSpace"
        || chart != "chart"
        || area != "plotArea"
        || !plot.ends_with("Chart")
        || ser != "ser"
    {
        return None;
    }
    let [role, trail @ ..] = tail else {
        return Some(SeriesElement::End(plot));
    };
    if role == "tx" {
        return (trail == ["v"] || trail == ["strRef", "strCache", "pt", "v"])
            .then_some(SeriesElement::Name);
    }
    let &(role, _) = CHART_ROLES.iter().find(|&&(key, _)| key == role)?;
    if trail == ["numRef", "numCache", "formatCode"] || trail == ["numLit", "formatCode"] {
        return Some(SeriesElement::Format(role));
    }
    (trail == ["numRef", "numCache", "pt", "v"]
        || trail == ["strRef", "strCache", "pt", "v"]
        || trail == ["numLit", "pt", "v"]
        || trail == ["strLit", "pt", "v"]
        || trail == ["multiLvlStrRef", "multiLvlStrCache", "lvl", "pt", "v"])
    .then_some(SeriesElement::Point(role))
}

fn render_chart(
    xml: &[u8],
    deadline: Instant,
    out: &mut AuditTextBuilder,
    range: &SourceRange,
) -> Option<bool> {
    let mut reader = quick_xml::NsReader::from_reader(xml);
    reader.config_mut().expand_empty_elements = true;
    let mut path: Vec<String> = Vec::new();
    let mut series = Series::default();
    let mut point = None;
    let mut point_format = None;
    let mut value = String::new();
    let mut ordinal = 0;
    let mut limited = false;
    loop {
        if Instant::now() >= deadline {
            return Some(true);
        }
        let (ns, event) = reader.read_resolved_event().ok()?;
        let chart = matches!(ns, ResolveResult::Bound(s) if s.as_ref() == CHART);
        match event {
            Event::Start(e) => {
                if path.len() >= 64 {
                    return None;
                }
                let tag = if chart {
                    std::str::from_utf8(e.local_name().as_ref())
                        .ok()?
                        .to_owned()
                } else {
                    String::new()
                };
                if tag == "pt" {
                    point_format = attr_value(&e, b"formatCode").ok()?;
                    point = attr_value(&e, b"idx")
                        .ok()?
                        .and_then(|v| v.parse::<u32>().ok());
                }
                if matches!(tag.as_str(), "v" | "formatCode") {
                    value.clear();
                }
                path.push(tag);
            }
            ev @ (Event::Text(_) | Event::GeneralRef(_) | Event::CData(_))
                if path
                    .last()
                    .is_some_and(|v| matches!(v.as_str(), "v" | "formatCode")) =>
            {
                value.push_str(&unescape_text(ev).ok()?);
            }
            Event::End(_) => {
                match series_element(&path) {
                    Some(SeriesElement::End(plot)) => {
                        ordinal += 1;
                        limited |= series.emit(plot, ordinal, out, range);
                        series = Series::default();
                    }
                    Some(SeriesElement::Name) => series.name.clone_from(&value),
                    Some(SeriesElement::Format(role)) => {
                        series.formats.insert(role, std::mem::take(&mut value));
                    }
                    Some(SeriesElement::Point(role)) => {
                        limited |= !series.append_point(role, point, &value, point_format.take());
                    }
                    None => {}
                }
                if path.pop()?.as_str() == "pt" {
                    point = None;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Some(limited || ordinal == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fmt::Write, time::Duration};

    fn render(series: &str) -> (String, bool) {
        let chart = format!(
            r#"<chartSpace xmlns="http://schemas.openxmlformats.org/drawingml/2006/chart">
                <chart><plotArea><bubbleChart>{series}</bubbleChart></plotArea></chart>
            </chartSpace>"#
        );
        let range = SourceRange::new(SourceRangeUnit::Slide, 3, 4, Some("chart1.xml".into()));
        let mut out = AuditTextBuilder::new(1_000_000, "pptx");
        out.read(range.clone());
        let limited = render_chart(
            chart.as_bytes(),
            Instant::now() + Duration::from_secs(10),
            &mut out,
            &range,
        )
        .unwrap();
        let (text, audit, clipped) = out.finish();
        assert!(!clipped);
        audit.validate(&text).unwrap();
        for unit in audit.content_units.unwrap() {
            assert_eq!(unit.kind, ContentUnitKind::Slide);
            assert_eq!(unit.ranges, std::slice::from_ref(&range));
        }
        (text, limited)
    }

    #[test]
    fn chart_roles_use_only_supported_paths_and_share_indices_within_each_series() {
        let xml = r#"
            <ser><tx><v>A&amp;B</v></tx>
              <cat><multiLvlStrRef><multiLvlStrCache>
                <lvl><pt idx="7"><v>甲</v></pt></lvl><lvl><pt idx="7"><v>乙</v></pt></lvl>
              </multiLvlStrCache></multiLvlStrRef></cat>
              <xVal><numLit><pt idx="7"><v>2</v></pt></numLit></xVal>
              <yVal><numRef><f>ignored</f><numCache><formatCode>0%</formatCode>
                <pt idx="7" formatCode="0.0%"><v>0.125</v></pt>
              </numCache></numRef></yVal>
              <bubbleSize><numLit><pt idx="7"><v>4</v></pt></numLit></bubbleSize>
              <dLbls><numLit><pt idx="7"><v>ignored</v></pt></numLit></dLbls>
              <val xmlns="urn:other"><numLit><pt idx="7"><v>ignored</v></pt></numLit></val>
              <val><pt idx="7"><v>ignored</v></pt></val>
            </ser>
            <ser><val><strLit><pt idx="7"><v><![CDATA[下一项]]></v></pt></strLit></val></ser>"#;
        let (text, limited) = render(xml);
        assert!(!limited);
        assert_eq!(text, "图表 bubbleChart，系列 A&B，点 7，类别 甲 / 乙，X 2，Y 0.125，缓存格式码 0%，数据点格式码 0.0%，按格式码显示值 12.5%，气泡大小 4\n图表 bubbleChart，系列 2，点 7，缓存值 下一项");
    }

    #[test]
    fn chart_expired_deadline_reports_a_gap_before_reading_or_emitting() {
        let range = SourceRange::new(SourceRangeUnit::Slide, 3, 4, None);
        let mut out = AuditTextBuilder::new(100, "pptx");
        let xml = br#"<chartSpace xmlns="http://schemas.openxmlformats.org/drawingml/2006/chart"><chart><plotArea><barChart><ser/></barChart></plotArea></chart></chartSpace>"#;
        assert_eq!(
            render_chart(xml, Instant::now(), &mut out, &range),
            Some(true)
        );
        let (text, audit, clipped) = out.finish();
        assert!(text.is_empty() && !clipped);
        assert!(audit.content_units.unwrap().is_empty());
    }

    #[test]
    fn chart_missing_indices_never_reuse_previous_values() {
        let (text, limited) = render(
            r#"<ser><val><numLit>
            <pt idx="1"><v>42</v></pt><pt><v>3</v></pt><pt idx="-1"><v>4</v></pt>
            </numLit></val></ser>"#,
        );
        assert!(limited);
        assert_eq!(text, "图表 bubbleChart，系列 1，点 1，缓存值 42");
    }

    #[test]
    fn chart_capacity_rejects_only_new_indices_and_preserves_late_roles() {
        let mut xml = String::from("<ser><val><numLit>");
        for index in 0..=4096 {
            write!(xml, r#"<pt idx="{index}"><v>{index}</v></pt>"#).unwrap();
        }
        xml.push_str(r#"</numLit></val><cat><strRef><strCache><pt idx="0"><v>补录</v></pt></strCache></strRef></cat></ser>"#);
        let (text, limited) = render(&xml);
        assert!(limited);
        assert_eq!(text.lines().count(), 4096);
        assert!(text.starts_with("图表 bubbleChart，系列 1，点 0，类别 补录，缓存值 0\n"));
        assert!(text.ends_with("点 4095，缓存值 4095"));
    }
}
