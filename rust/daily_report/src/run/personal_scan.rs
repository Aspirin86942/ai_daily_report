//! Adapt the native scanner's bounded semantic excerpts to the personal report.
//! Scan identities describe a frozen observation, never an archive version.
use super::{app::App, input};
use crate::{
    evidence::EvidencePermissions,
    infra::json::digest,
    reports::{
        data::{EvidenceRef, ReportSource},
        personal::{omission, Material, Selection, MAX_FILE_CHARS},
    },
    scan::sources::{range_spans, ranges_for, AllocatedExcerpt, ExcerptBlock},
    types::{file_source_id, ReportRequest},
    ReportError,
};
use daily_parsers::contract::{ContentUnit, ContentUnitKind, SourceRangeUnit};
use daily_parsers::settings::EngineStatus;
use serde_json::json;
use std::path::Path;

fn invalid_units() -> ReportError {
    ReportError::new("SCAN_SOURCE_INVALID", "扫描摘录的结构位置与原文不一致")
}

fn short_text_has_gap(units: &[ContentUnit], excerpt: &AllocatedExcerpt) -> bool {
    let extent = |kind| {
        units
            .iter()
            .flat_map(|u| &u.ranges)
            .filter(|r| r.unit == kind)
            .map(|r| (r.start, r.end))
            .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))
    };
    let bytes = extent(SourceRangeUnit::Byte);
    let chars = extent(SourceRangeUnit::TextChar);
    // A missing prefix or suffix cannot separate retained statements.
    let separates = |start, end, extent: Option<(u64, u64)>| {
        extent.is_none_or(|(first, last)| first < start && end < last)
    };
    if excerpt.omitted_ranges.iter().any(|range| {
        let extent = match range.unit {
            SourceRangeUnit::Byte => bytes,
            SourceRangeUnit::TextChar => chars,
            _ => return false,
        };
        separates(range.start, range.end, extent)
    }) {
        return true;
    }
    let mut windows = range_spans(
        excerpt.read_ranges.as_deref().unwrap_or_default(),
        SourceRangeUnit::Byte,
    );
    windows.sort_unstable();
    let mut windows = windows.into_iter();
    let Some((_, mut through)) = windows.next() else {
        return false;
    };
    windows.any(|(start, end)| {
        let disjoint = start > through && separates(through, start, bytes);
        through = through.max(end);
        disjoint
    })
}

fn validate_excerpt_layout(
    units: &[ContentUnit],
    excerpt: &AllocatedExcerpt,
    total: usize,
) -> Result<(), ReportError> {
    if units
        .iter()
        .any(|u| u.text_start >= u.text_end || u.text_end > total as u64)
        || units
            .windows(2)
            .any(|pair| pair[0].text_end > pair[1].text_start)
        || excerpt
            .blocks
            .last()
            .is_some_and(|block| block.end != units.len())
        || excerpt
            .blocks
            .windows(2)
            .any(|pair| pair[0].end >= pair[1].end)
    {
        return Err(invalid_units());
    }

    Ok(())
}

fn is_continuous_short_note(
    source: &ReportSource,
    units: &[ContentUnit],
    excerpt: &AllocatedExcerpt,
    total: usize,
) -> bool {
    total <= 512
        && matches!(
            source.extension.as_deref(),
            Some(".md" | ".txt" | ".log" | ".json")
        )
        && units.iter().all(|u| {
            matches!(
                u.kind,
                ContentUnitKind::Heading | ContentUnitKind::Paragraph | ContentUnitKind::Text
            )
        })
        && !short_text_has_gap(units, excerpt)
}

struct ExcerptFile<'a> {
    excerpt: &'a AllocatedExcerpt,
    path: &'a Path,
    raw_hash: &'a str,
    offsets: Vec<usize>,
    extraction_id: String,
    version_id: String,
}

impl ExcerptFile<'_> {
    fn build_block_material(
        &self,
        source: &ReportSource,
        first: usize,
        boundary: &ExcerptBlock,
        start_char: usize,
        end_char: usize,
    ) -> Result<Material, ReportError> {
        let text = &self.excerpt.text;
        let offsets = &self.offsets;
        let quote = &text[offsets[start_char]..offsets[end_char]];
        let quote_hash = digest(quote.as_bytes());
        let mut block = source.clone();
        let file_id = &source.source_id;
        if first != 0 {
            block.source_id = file_source_id(&format!("{file_id}/{start_char}"));
        }
        let units = self.excerpt.units.as_deref().unwrap_or_default();
        let block_units = &units[first..boundary.end];
        let ranges = if units.is_empty() {
            self.excerpt.ranges.clone().unwrap_or_default()
        } else {
            ranges_for(block_units)
        };
        let context: Vec<_> = boundary.inherited.iter().map(|&index| {
            let unit = units.get(index).filter(|_| index < first).ok_or_else(invalid_units)?;
            Ok(json!({
                "text": &text[offsets[unit.text_start as usize]..offsets[unit.text_end as usize]],
                "ranges": unit.ranges,
            }))
        }).collect::<Result<_, ReportError>>()?;
        block.coverage_limits["personal"] = json!({
            "absolute_path": self.path, "input_mode": "scan", "selection_basis": "modified_at",
            "file_source_id": file_id, "excerpt_start": start_char, "excerpt_end": end_char,
            "context": context,
        });
        block.coverage_limits["evidence_audit"]["excerpt_ranges"] = json!(ranges);
        block.excerpt_chars = end_char - start_char;
        block.excerpt_sha256 = quote_hash.clone();
        let evidence = EvidenceRef {
            source_id: block.source_id.clone(),
            version_id: self.version_id.clone(),
            extraction_id: self.extraction_id.clone(),
            unit_id: format!("scan-excerpt:{quote_hash}"),
            side: "current".into(),
            raw_sha256: self.raw_hash.into(),
            unit_sha256: quote_hash.clone(),
            quote: quote.to_owned(),
            quote_sha256: quote_hash,
            unit_char_start: 0,
            input_start: 0,
            input_end: block.excerpt_chars,
            ranges,
        };
        let priority = if block_units.iter().any(|u| u.kind == ContentUnitKind::Total) {
            1
        } else {
            2
        };
        Ok(Material {
            source: block,
            text: quote.to_owned(),
            evidence: vec![evidence],
            priority,
        })
    }
}

fn materials(
    mut source: ReportSource,
    excerpt: &AllocatedExcerpt,
    path: &Path,
    run_id: &str,
) -> Result<Vec<Material>, ReportError> {
    let raw_hash = source.content_sha256.as_deref().ok_or_else(invalid_units)?;
    let file = ExcerptFile {
        extraction_id: format!("scan:{run_id}:{}", source.source_id),
        version_id: format!("scan-content:{raw_hash}"),
        excerpt,
        raw_hash,
        path,
        offsets: excerpt
            .text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain([excerpt.text.len()])
            .collect(),
    };
    let units = excerpt.units.as_deref().unwrap_or_default();
    let total = file.offsets.len() - 1;
    validate_excerpt_layout(units, excerpt, total)?;
    let file_block = ExcerptBlock {
        end: units.len(),
        inherited: Vec::new(),
    };
    let blocks =
        if excerpt.blocks.is_empty() || is_continuous_short_note(&source, units, excerpt, total) {
            std::slice::from_ref(&file_block)
        } else {
            &excerpt.blocks
        };

    if blocks.len() > 1 {
        source.coverage_limits["shared_file_metadata"] = true.into();
    }
    let mut result = Vec::with_capacity(blocks.len());
    let (mut first, mut start_char) = (0, 0);
    for boundary in blocks {
        let end = boundary.end;
        let end_char = units.get(end).map_or(total, |u| u.text_start as usize);
        if end_char <= start_char {
            return Err(invalid_units());
        }
        result.push(file.build_block_material(&source, first, boundary, start_char, end_char)?);
        if first == 0 && end < units.len() {
            // 首块保存文件级配置。模型选材可能跳过首块，权限、识字标记和定位必须逐块自足。
            let limits = &mut source.coverage_limits;
            limits
                .as_object_mut()
                .ok_or_else(invalid_units)?
                .retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "evidence_audit" | "ocr" | "shared_file_metadata"
                    )
                });
            let audit = limits["evidence_audit"]
                .as_object_mut()
                .ok_or_else(invalid_units)?;
            audit.remove("algorithm_versions");
            audit.remove("pdf_page_audit");
        }
        (first, start_char) = (end, end_char);
    }
    // File-wide ranges travel with the first block.
    excerpt.write_file_ranges(&mut result[0].source.coverage_limits["evidence_audit"]);
    Ok(result)
}

pub fn prepare(app: &App, request: &ReportRequest) -> Result<Selection, ReportError> {
    let notes = input::personal_notes(
        &app.config.report.notes_dir,
        request.context.target_date,
        &request.input,
    )?;
    let selection = Selection::from_user_note(notes, request.context.started_at);
    select_files(
        &app.config,
        &request.context.run_id,
        selection,
        app.scan(request)?,
    )
}

fn select_files(
    config: &crate::config::AppConfig,
    run_id: &str,
    mut selection: Selection,
    mut scan: crate::scan::ScanResult,
) -> Result<Selection, ReportError> {
    selection.summary.incomplete_inventory = scan.status != EngineStatus::Ok;
    selection.summary.observed_files = scan.files.len() as u64;
    input::scan_gaps(&scan, &mut selection.gaps)?;
    scan.files.sort_by(|a, b| {
        a.source_id
            .cmp(&b.source_id)
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });
    let permissions = EvidencePermissions::new(config);
    let mut selection_gaps = Vec::new();
    let mut file_chars = 0;
    for file in scan.files {
        let mut source = input::report_source(&file, &scan.source_profile)?;
        let (tags, omission) = input::file_gaps(&file, &mut selection.gaps);
        selection.summary.inspected_files += 1;
        let path = &file.relative_path;
        let absolute = config.paths.work_dir.join(path);
        let mut omit = |reason, message| {
            selection.summary.omit(reason, path);
            selection_gaps.push(input::file_gap(
                &file,
                "SCAN_SOURCE_OMITTED",
                "selection",
                message,
            ));
        };
        if !permissions
            .as_ref()
            .is_some_and(|policy| policy.permits(&absolute))
        {
            omit(omission::OUT_OF_SCOPE, "使用权限范围外，未采纳。");
            continue;
        }
        if !source.usable() {
            omit(omission.0, omission.1);
            continue;
        }
        let chars = source.excerpt_chars;
        if file_chars + chars > MAX_FILE_CHARS {
            // Keep the complete scanner excerpt; never cut a sentence or table row here.
            omit(
                omission::BUDGET,
                &format!("超过本次 {MAX_FILE_CHARS} 字文件材料预算，未采纳。"),
            );
            continue;
        }
        source.coverage_limits = file.report_limits(&scan.source_profile, tags);
        selection
            .materials
            .extend(materials(source, &file.excerpt, &absolute, run_id)?);
        selection.summary.selected_files += 1;
        selection.summary.selected_chars += chars;
        file_chars += chars;
    }
    input::sort_gaps(&mut selection.gaps);
    selection.gaps.extend(selection_gaps);
    selection.validate_admission()?;
    Ok(selection)
}

#[cfg(test)]
mod tests;
