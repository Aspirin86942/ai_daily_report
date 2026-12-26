use super::{
    allocation::{allocate_excerpts, ExcerptInput},
    config::char_budget,
    parse::{self, Candidate},
    scheduler::Scheduler,
    sources::{FileObservation, ScanBenchFile, ScannedFile, SourceProfile},
};
use chrono::{DateTime, Utc};
use daily_parsers::settings::{
    Diagnostic, EngineStatus, NormalizedScannerSettings, RefillRoundAudit,
};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct ScanResult {
    pub status: EngineStatus,
    pub warnings: Vec<Diagnostic>,
    pub stats: ScanStats,
    pub peak_pdf_requests_in_flight: u64,
    pub files: Vec<ScannedFile>,
    pub source_profile: SourceProfile,
}

#[derive(Debug, Clone, Default)]
pub struct ScanStats {
    pub parse_attempt_count: u64,
    pub parse_cache_lookup_count: u64,
    pub parse_cache_all_hit: Option<bool>,
    pub classify_attempt_count: u64,
    pub classification_cache_lookup_count: u64,
    pub refunded_classification_pages: u64,
    pub refill_rounds: Vec<RefillRoundAudit>,
    pub rendered_chars: u64,
    pub reserved_chars: u64,
    pub snapshot_hit: bool,
    pub discovery_ms: u64,
    pub snapshot_lookup_ms: u64,
    pub parse_ms: u64,
    pub allocation_ms: u64,
    pub total_duration_ms: u64,
    pub cache_commit_ms: u64,
}

pub(super) struct Scan<'a> {
    pub files: &'a [Candidate],
    pub observed_at: DateTime<Utc>,
    pub profile: &'a NormalizedScannerSettings,
    pub warnings: Vec<Diagnostic>,
    pub scheduler: &'a Scheduler<'a>,
    pub discovery_failed: bool,
    pub snapshot_hit: bool,
    pub discovery_ms: u64,
    pub parse_ms: u64,
    pub snapshot_ms: u64,
}

pub(super) fn assemble<const BENCHMARK: bool>(
    scan: Scan<'_>,
    benchmark: &mut Vec<ScanBenchFile>,
) -> ScanResult {
    let allocation_started = BENCHMARK.then(Instant::now);
    let excerpt_inputs: Vec<_> = scan
        .files
        .iter()
        .map(|file| {
            let result = file.result().obtained().map(|(result, _)| result);
            let content = result.map_or("", |result| result.content.as_str());
            ExcerptInput {
                relative_path: &file.relative_path,
                file_identity: &file.file.file_identity,
                extension: &file.file.extension,
                content,
                content_chars: content.chars().count(),
                evidence_audit: result.and_then(|result| result.evidence_audit.as_ref()),
                size_bytes: file.file.size_bytes,
                truncated: result.is_some_and(|result| result.truncated),
            }
        })
        .collect();
    let budget = char_budget(scan.profile);
    let excerpts = allocate_excerpts(
        &excerpt_inputs,
        budget as usize,
        &scan.profile.parse.excerpt_priority_paths,
    );
    let mut warnings = scan.warnings;
    let mut stats = ScanStats {
        snapshot_hit: scan.snapshot_hit,
        parse_cache_lookup_count: scan.scheduler.lookup_count,
        classification_cache_lookup_count: scan.scheduler.pdf_lookup_count,
        refunded_classification_pages: scan.scheduler.pages_refunded,
        discovery_ms: scan.discovery_ms,
        snapshot_lookup_ms: scan.snapshot_ms,
        parse_ms: scan.parse_ms,
        reserved_chars: budget,
        ..Default::default()
    };
    let mut files = Vec::with_capacity(scan.files.len());
    if BENCHMARK {
        benchmark.reserve_exact(scan.files.len());
    }
    let mut parse_hits = 0;
    for (index, (file, excerpt)) in scan.files.iter().zip(excerpts).enumerate() {
        let observation = FileObservation::new(file);
        let source = observation.source(excerpt, scan.profile);
        if BENCHMARK {
            benchmark.push(observation.benchmark(&excerpt_inputs[index]));
        }
        parse_hits += observation.cache_hits;
        stats.rendered_chars += source.excerpt.chars as u64;
        stats.parse_attempt_count += u64::from(observation.parse_attempted);
        stats.classify_attempt_count += u64::from(observation.classify_attempted);
        warnings.extend(observation.diagnostic);
        files.push(source);
    }
    warnings.truncate(100_000);
    let lookups = stats.parse_cache_lookup_count;
    stats.parse_cache_all_hit = (lookups != 0).then_some(parse_hits == lookups);
    let source_profile = SourceProfile::new(scan.profile, scan.observed_at);
    stats.allocation_ms = allocation_started.map_or(0, parse::elapsed_ms);
    let status = if scan.discovery_failed {
        EngineStatus::Error
    } else if warnings.is_empty() {
        EngineStatus::Ok
    } else {
        EngineStatus::Partial
    };
    ScanResult {
        status,
        warnings,
        stats,
        peak_pdf_requests_in_flight: scan.scheduler.pdf_activity.peak(),
        files,
        source_profile,
    }
}
