use super::{
    cache::{CacheKey, CacheReference, CacheSnapshot, ScanCache},
    config,
    parse::{Candidate, Outcome},
    scheduler::{Scheduler, REFILL_ROUNDS},
};
use crate::{infra::json::digest, ReportError};
use daily_parsers::{
    discovery::DiscoveryRequest,
    settings::{NormalizedScannerSettings, ParseStatus, RefillRoundAudit},
    PARSER_CONTENT_IDENTITY,
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const SNAPSHOT_POLICY: &str = "scan_snapshot_v4";

pub(super) fn snapshot_key(
    request: &DiscoveryRequest,
    profile: &NormalizedScannerSettings,
    files: &[Candidate],
    pdf_identity: Option<&str>,
) -> Result<String, ReportError> {
    let candidates: Vec<_> = files
        .iter()
        .map(|file| {
            (
                &file.relative_path,
                &file.file.file_identity,
                &file.file.source_version,
                file.guard.as_ref().map(|guard| (guard.kind, &guard.sha256)),
            )
        })
        .collect();
    Ok(digest(&serde_json::to_vec(&(
        SNAPSHOT_POLICY,
        PARSER_CONTENT_IDENTITY,
        pdf_identity,
        &request.work_dir,
        request.start_date,
        request.end_date,
        request.window_start_utc,
        request.window_end_utc,
        config::SnapshotRules(profile),
        candidates,
    ))?))
}

// Keep the v4 JSON tuple and the eight-byte origin prefix readable by older packages.
#[derive(PartialEq, Serialize, Deserialize)]
struct SnapshotRow<'a>(
    #[serde(borrow)] Cow<'a, str>,
    ParseStatus,
    Option<Cow<'a, str>>,
    Option<Cow<'a, CacheKey>>,
    Option<(u64, bool)>,
);

type SnapshotManifest<'a> = (
    Cow<'a, str>,
    u64,
    u64,
    u64,
    u64,
    Cow<'a, [RefillRoundAudit]>,
    Vec<SnapshotRow<'a>>,
);

fn snapshot_rows(files: &[Candidate]) -> impl Iterator<Item = Option<SnapshotRow<'_>>> {
    files.iter().flat_map(|file| {
        file.results().map(move |result| {
            let outcome = &result.outcome;
            if matches!(outcome, Outcome::Failed { .. })
                || matches!(outcome, Outcome::Omitted(_)) && result.pdf.is_some()
            {
                return None;
            }
            Some(SnapshotRow(
                Cow::Borrowed(&file.relative_path),
                outcome.status(),
                outcome.reason().map(Cow::Borrowed),
                result.query.as_ref().map(|query| Cow::Borrowed(&query.key)),
                result
                    .pdf
                    .as_ref()
                    .map(|pdf| (pdf.charged_pages, pdf.extraction_slot)),
            ))
        })
    })
}

fn references(files: &[Candidate]) -> impl Iterator<Item = (&CacheKey, bool)> {
    files
        .iter()
        .flat_map(Candidate::results)
        .filter_map(|result| {
            let key = &result.query.as_ref()?.key;
            match result.outcome {
                Outcome::Parsed { .. } => Some((key, true)),
                Outcome::Negative(_) => Some((key, false)),
                _ => None,
            }
        })
}

pub(super) fn snapshot_manifest(
    files: &[Candidate],
    scheduler: &Scheduler<'_>,
    key: String,
) -> Result<Option<CacheSnapshot>, ReportError> {
    let Some(rows) = snapshot_rows(files).collect() else {
        return Ok(None);
    };
    let profile = scheduler.profile;
    let plan: SnapshotManifest<'_> = (
        Cow::Borrowed(SNAPSHOT_POLICY),
        profile.max_candidate_files,
        profile.max_pdf_text_extractions,
        profile.max_total_pdf_classification_pages,
        config::char_budget(profile),
        Cow::Borrowed(&scheduler.rounds),
        rows,
    );
    let references = references(files)
        .map(|(key, parsed)| {
            if parsed {
                CacheReference::Parse(key.clone())
            } else {
                CacheReference::Negative(key.clone())
            }
        })
        .collect();
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let origin = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX).max(1);
    let mut manifest = origin.to_le_bytes().to_vec();
    serde_json::to_writer(&mut manifest, &plan)?;
    Ok(Some(CacheSnapshot {
        key,
        manifest,
        references,
    }))
}

impl Scheduler<'_> {
    // Verify the saved admissions with the same reservation and refund rules.
    // No worker lanes, ready queues, pool threads or new parser requests are needed.
    pub fn restore_snapshot(
        &mut self,
        files: &mut [Candidate],
        cache: &mut ScanCache,
        key: &str,
        pdf_identity: Option<&str>,
    ) -> Result<Option<u64>, ReportError> {
        let Some(snapshot) = cache.read_snapshot(key)? else {
            return Ok(None);
        };
        let Ok((policy, candidates, extractions, pages, chars, rounds, rows)) =
            serde_json::from_slice::<SnapshotManifest<'_>>(&snapshot.manifest[8..])
        else {
            return Ok(None);
        };
        if policy != SNAPSHOT_POLICY
            || candidates != self.profile.max_candidate_files
            || extractions != self.profile.max_pdf_text_extractions
            || pages != self.profile.max_total_pdf_classification_pages
            || chars != config::char_budget(self.profile)
            || rounds.len() as u64 > REFILL_ROUNDS
        {
            return Ok(None);
        }

        let keys = rows.iter().filter_map(|row| row.3.as_deref()).collect();
        let pending: Vec<_> = files
            .iter()
            .enumerate()
            .filter_map(|(i, file)| file.completed.is_none().then_some(i))
            .collect();
        let verified = self
            .run_waves(files, cache, pdf_identity, Some(&keys))
            .and_then(|complete| {
                if !complete
                    || Instant::now() >= self.deadline
                    || self.rounds != rounds.as_ref()
                    || snapshot_rows(files).ne(rows.into_iter().map(Some))
                {
                    return Ok(false);
                }
                cache.accept_snapshot(key, &snapshot, &self.hits, references(files))
            });
        if matches!(verified, Ok(true)) {
            return Ok(Some(snapshot.origin));
        }

        let mut untouched = true;
        for index in pending {
            untouched &= files[index].completed.take().is_none();
            files[index].ocr = None;
        }
        self.discard_replay(untouched);
        verified.map(|_| None)
    }
}
