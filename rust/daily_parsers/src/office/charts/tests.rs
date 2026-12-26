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
