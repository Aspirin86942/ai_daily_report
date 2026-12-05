use super::{
    cache::{CacheKey, CacheQuery, CacheReference, CacheSnapshot, ScanCache},
    config,
    parse::{self, Candidate, Completed, Outcome, PDF},
    scheduler::{
        read_cached, refill_round, refunded_pages, reserve_pages, Scheduler, PDF_PAGE_QUOTA,
        REFILL_ROUNDS,
    },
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
    let mut rules = profile.clone();
    // Scheduling resources affect when work finishes, never which inputs are admitted.
    rules.execution.max_workers = 1;
    Ok(digest(&serde_json::to_vec(&(
        SNAPSHOT_POLICY,
        PARSER_CONTENT_IDENTITY,
        pdf_identity,
        &request.work_dir,
        request.start_date,
        request.end_date,
        request.window_start_utc,
        request.window_end_utc,
        config::SnapshotRules(&rules),
        candidates,
    ))?))
}

// Keep the v4 JSON tuple and the eight-byte origin prefix readable by older packages.
#[derive(PartialEq, Serialize, Deserialize)]
struct SnapshotRow<'a>(
    Cow<'a, str>,
    ParseStatus,
    Option<Cow<'a, str>>,
    Option<Cow<'a, CacheKey>>,
    Option<(u64, bool)>,
);

impl<'a> SnapshotRow<'a> {
    fn new(file: &'a Candidate, complete: &'a Completed) -> Self {
        Self(
            Cow::Borrowed(&file.relative_path),
            complete.outcome.status(),
            complete.outcome.reason().map(Cow::Borrowed),
            complete
                .query
                .as_ref()
                .map(|query| Cow::Borrowed(&query.key)),
            complete
                .pdf
                .as_ref()
                .map(|pdf| (pdf.charged_pages, pdf.extraction_slot)),
        )
    }
}

type SnapshotManifest<'a> = (
    Cow<'a, str>,
    u64,
    u64,
    u64,
    u64,
    Cow<'a, [RefillRoundAudit]>,
    Vec<SnapshotRow<'a>>,
);

fn snapshot_limits(profile: &NormalizedScannerSettings) -> [u64; 4] {
    [
        profile.max_candidate_files,
        profile.max_pdf_text_extractions,
        profile.max_total_pdf_classification_pages,
        config::char_budget(profile),
    ]
}

fn snapshot_reference(complete: &Completed) -> Option<(&CacheKey, bool)> {
    let key = &complete.query.as_ref()?.key;
    match complete.outcome {
        Outcome::Parsed { .. } => Some((key, true)),
        Outcome::Negative(_) => Some((key, false)),
        _ => None,
    }
}

pub(super) fn snapshot_manifest(
    files: &[Candidate],
    profile: &NormalizedScannerSettings,
    scheduler: &Scheduler<'_>,
    key: String,
) -> Result<Option<CacheSnapshot>, ReportError> {
    let mut rows = Vec::with_capacity(files.len());
    let mut references = Vec::new();
    for (file, complete) in files
        .iter()
        .flat_map(|file| file.results().map(move |complete| (file, complete)))
    {
        if matches!(complete.outcome, Outcome::Failed { .. })
            || (matches!(complete.outcome, Outcome::Omitted(_)) && complete.pdf.is_some())
        {
            return Ok(None);
        }
        if let Some((key, parsed)) = snapshot_reference(complete) {
            references.push(if parsed {
                CacheReference::Parse(key.clone())
            } else {
                CacheReference::Negative(key.clone())
            });
        }
        rows.push(SnapshotRow::new(file, complete));
    }
    let [files, extractions, pages, chars] = snapshot_limits(profile);
    let plan: SnapshotManifest<'_> = (
        Cow::Borrowed(SNAPSHOT_POLICY),
        files,
        extractions,
        pages,
        chars,
        Cow::Borrowed(&scheduler.rounds),
        rows,
    );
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
            || [candidates, extractions, pages, chars] != snapshot_limits(self.profile)
            || rounds.len() as u64 > REFILL_ROUNDS
        {
            return Ok(None);
        }

        let mut rows = rows.iter().peekable();
        let mut plan = Vec::with_capacity(files.len());
        for file in files.iter() {
            let Some(row) = rows.next().filter(|row| row.0 == file.relative_path) else {
                return Ok(None);
            };
            let ocr = rows.next_if(|row| row.0 == file.relative_path);
            let query = if file.completed.is_none() && row.3.is_some() {
                let Some(query) = self.snapshot_query(file, row, pdf_identity) else {
                    return Ok(None);
                };
                Some(query)
            } else {
                None
            };
            plan.push((row, ocr, query));
        }
        if rows.next().is_some() {
            return Ok(None);
        }
        let queries = plan
            .iter()
            .filter_map(|(_, _, query)| query.as_ref().map(|(query, _)| query));
        let mut lookup_count = queries.clone().count() as u64;
        let pdf_lookup_count = queries
            .clone()
            .filter(|query| query.pdf_window.is_some())
            .count() as u64;
        let mut hits = cache.lookup(queries)?;
        let mut native = Vec::with_capacity(files.len());
        for (file, (row, _, query)) in files.iter().zip(&plan) {
            let restored = match query {
                Some((query, extract)) => {
                    let Some(complete) =
                        read_cached(file, query, *extract, &mut hits, self.root, self.deadline)
                    else {
                        return Ok(None);
                    };
                    Some(complete)
                }
                None if file.completed.is_some() => None,
                None if file.backend == Some(PDF) => {
                    Some(Completed::new(Outcome::Omitted(PDF_PAGE_QUOTA)))
                }
                None => return Ok(None),
            };
            let complete = restored
                .as_ref()
                .or(file.completed.as_ref())
                .expect("restored native result");
            if *row != &SnapshotRow::new(file, complete)
                || matches!(complete.outcome, Outcome::Failed { .. })
            {
                return Ok(None);
            }
            native.push(restored);
        }
        let Some(refunded) = self.verify_reservations(files, &native, &rounds, pdf_identity)?
        else {
            return Ok(None);
        };

        let mut ocr: Vec<_> = std::iter::repeat_with(|| None).take(files.len()).collect();
        if self.profile.parse.pdf.image_ocr.is_some() {
            let source = files.iter().zip(&native).map(|(file, restored)| {
                (
                    file,
                    restored
                        .as_ref()
                        .or(file.completed.as_ref())
                        .expect("restored native result"),
                )
            });
            let ocr_plan = self.plan_ocr(source, pdf_identity);
            let queries = ocr_plan
                .iter()
                .filter_map(|(_, action)| action.as_ref().ok());
            lookup_count += queries.clone().count() as u64;
            hits.extend(cache.lookup(queries)?);
            for (index, action) in &ocr_plan {
                let complete = match action {
                    Ok(query) => read_cached(
                        &files[*index],
                        query,
                        true,
                        &mut hits,
                        self.root,
                        self.deadline,
                    )
                    .filter(|complete| matches!(complete.outcome, Outcome::Parsed { .. })),
                    Err(reason) => Some(Completed::new(Outcome::Omitted(reason))),
                };
                if complete.is_none() {
                    return Ok(None);
                }
                ocr[*index] = complete;
            }
        }
        for ((file, (_, row, _)), complete) in files.iter().zip(&plan).zip(&ocr) {
            if *row
                != complete
                    .as_ref()
                    .map(|complete| SnapshotRow::new(file, complete))
                    .as_ref()
            {
                return Ok(None);
            }
        }
        let expected = files
            .iter()
            .zip(&native)
            .zip(&ocr)
            .flat_map(|((file, native), ocr)| {
                native
                    .as_ref()
                    .or(file.completed.as_ref())
                    .into_iter()
                    .chain(ocr)
            })
            .filter_map(snapshot_reference);
        if Instant::now() >= self.deadline
            || !cache.accept_snapshot(key, &snapshot, &hits, expected)?
        {
            return Ok(None);
        }
        for ((file, native), ocr) in files.iter_mut().zip(native).zip(ocr) {
            file.completed = native.or(file.completed.take());
            file.ocr = ocr;
        }
        self.hits = hits;
        self.lookup_count = lookup_count;
        self.pdf_lookup_count = pdf_lookup_count;
        self.pages_refunded = refunded;
        self.rounds = rounds.into_owned();
        Ok(Some(snapshot.origin))
    }

    // Verify the saved admissions with the same reservation and refund rules.
    // No worker lanes, ready queues, pool threads or new parser requests are needed.
    fn verify_reservations(
        &self,
        files: &[Candidate],
        native: &[Option<Completed>],
        rounds: &[RefillRoundAudit],
        pdf_identity: Option<&str>,
    ) -> Result<Option<u64>, ReportError> {
        let mut pending: Vec<_> = files
            .iter()
            .zip(native)
            .filter_map(|(file, complete)| Some((file, complete.as_ref()?)))
            .collect();
        let mut pages = self.profile.max_total_pdf_classification_pages;
        let mut extractions = self.profile.max_pdf_text_extractions;
        let mut refunded = 0;
        let mut expected_rounds = rounds.iter();
        for wave in 0..=REFILL_ROUNDS {
            let start_pages = pages;
            let start_extractions = extractions;
            let mut refund = 0;
            let mut refill_keys = Vec::new();
            let mut later = Vec::new();
            for (file, complete) in pending {
                let backend = file.backend.expect("admitted source has a parser");
                if backend == PDF {
                    let Some(held) =
                        reserve_pages(&mut pages, self.profile.parse.pdf.max_pages, wave)
                    else {
                        later.push((file, complete));
                        continue;
                    };
                    let extract =
                        extractions > 0 && matches!(complete.outcome, Outcome::Parsed { .. });
                    if complete.pdf.as_ref().is_none_or(|pdf| {
                        pdf.charged_pages != held || pdf.extraction_slot != extract
                    }) {
                        return Ok(None);
                    }
                    extractions -= u64::from(extract);
                    refund += refunded_pages(held, complete);
                    if wave > 0 {
                        refill_keys.push(
                            parse::query(file, backend, self.profile, held, pdf_identity).key,
                        );
                    }
                } else if complete.query.is_none() || complete.pdf.is_some() {
                    return Ok(None);
                }
            }
            if !refill_keys.is_empty()
                && expected_rounds.next()
                    != Some(&refill_round(
                        wave,
                        &refill_keys,
                        start_pages - pages,
                        start_extractions - extractions,
                        refund,
                    )?)
            {
                return Ok(None);
            }
            refunded += refund;
            pages += refund;
            pending = later;
            if pending.is_empty() {
                break;
            }
        }
        Ok((expected_rounds.next().is_none()
            && pending
                .iter()
                .all(|(_, complete)| matches!(complete.outcome, Outcome::Omitted(PDF_PAGE_QUOTA))))
        .then_some(refunded))
    }

    fn snapshot_query(
        &self,
        file: &Candidate,
        row: &SnapshotRow<'_>,
        pdf_identity: Option<&str>,
    ) -> Option<(CacheQuery, bool)> {
        let backend = file.backend?;
        let key = row.3.as_deref()?;
        let (pages, extract) = match row.4 {
            Some((pages, extract))
                if backend == PDF && (1..=self.profile.parse.pdf.max_pages).contains(&pages) =>
            {
                (pages, extract)
            }
            None if backend != PDF => (0, false),
            _ => return None,
        };
        let mut query = parse::query(file, backend, self.profile, pages, pdf_identity);
        if &query.key != key && row.2.as_deref() == Some("pdf_text_extraction_quota_exhausted") {
            query = parse::inspection_query(&query);
        }
        (&query.key == key).then_some((query, extract))
    }
}
