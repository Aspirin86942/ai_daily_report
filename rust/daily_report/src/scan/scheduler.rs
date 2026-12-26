use super::{
    cache::{
        CacheBatch, CacheHits, CacheKey, CacheQuery, CacheSnapshot, CacheValue, CachedNegative,
        CachedParse, PdfNegative, PdfObservation, PdfWindow, ScanCache,
    },
    config::{char_budget, MIB},
    parse::{self, Candidate, Completed, Outcome, PdfScan, PDF},
    pdf::{PdfActivity, PdfClient},
    reason,
    source_guard::{self, Access},
};
use crate::{infra::json::digest, ReportError};
use daily_parsers::{
    contract::{ClassifyResult, ClassifyStatus, ParserBackend, WorkerLane, OCR_PAGES_PER_FILE},
    pdf_wire::PdfNegativeKind,
    settings::{ErrorCode, NormalizedScannerSettings, ParseStatus, RefillRoundAudit},
};
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use std::{
    collections::{HashSet, VecDeque},
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    sync::{mpsc, Arc, LazyLock, Mutex, MutexGuard},
    time::Instant,
};

pub(super) const REFILL_ROUNDS: u64 = 2;

#[cfg(test)]
thread_local! {
    pub(super) static SCAN_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

const PDF_LANES: usize = 2;
const WORKING_SET_LIMIT: u64 = 52 * MIB;
const PDF_WORKING_SET: u64 = 20 * MIB + MIB / 2;

pub(super) struct Scheduler<'a> {
    root: &'a Path,
    pdf_path: &'a Path,
    pub(super) profile: &'a NormalizedScannerSettings,
    pub(super) deadline: Instant,
    pdf_clients: [Mutex<PdfClient>; PDF_LANES],
    pub pdf_activity: Arc<PdfActivity>,
    pool: Option<rayon::ThreadPool>,
    page_slots_left: u64,
    extraction_slots_left: u64,
    pub hits: CacheHits,
    pub rounds: Vec<RefillRoundAudit>,
    pub pages_refunded: u64,
    pub lookup_count: u64,
    pub pdf_lookup_count: u64,
}

impl<'a> Scheduler<'a> {
    pub fn new(
        root: &'a Path,
        profile: &'a NormalizedScannerSettings,
        deadline: Instant,
        pdf_path: &'a Path,
    ) -> Self {
        let pdf_activity = Arc::new(PdfActivity::default());
        Self {
            root,
            pdf_path,
            profile,
            deadline,
            pdf_clients: std::array::from_fn(|_| {
                Mutex::new(PdfClient::new(
                    pdf_path.to_owned(),
                    profile,
                    Arc::clone(&pdf_activity),
                ))
            }),
            pdf_activity,
            pool: None,
            page_slots_left: profile.max_total_pdf_classification_pages,
            extraction_slots_left: profile.max_pdf_text_extractions,
            hits: CacheHits::default(),
            rounds: Vec::new(),
            pages_refunded: 0,
            lookup_count: 0,
            pdf_lookup_count: 0,
        }
    }

    fn prepare_pool(&mut self, count: usize) -> Result<(), ReportError> {
        let workers = count.min(self.profile.execution.max_workers as usize);
        if workers > 1 && self.pool.is_none() {
            self.pool = Some(
                rayon::ThreadPoolBuilder::new()
                    .num_threads(workers)
                    .build()
                    .map_err(|error| ReportError::new("SCAN_POOL_FAILED", error.to_string()))?,
            );
        }
        Ok(())
    }

    #[cfg(windows)]
    fn prepare_cloud_files(&self, batch: &mut Vec<&mut Candidate>, attempts_left: &mut usize) {
        // 按候选顺序申请下载。下载失败也消耗一次额度，仍允许后续本地文件补位。
        batch.retain_mut(|file| {
            let budget = parse::extension_timeout(&self.profile.execution, &file.file.extension);
            let until = self
                .deadline
                .min(Instant::now() + std::time::Duration::from_millis(budget));
            let outcome = match file.file.recall_if_needed(self.root, until, attempts_left) {
                Ok(true) => return true,
                Ok(false) => Outcome::Omitted(reason::CANDIDATE_LIMIT),
                Err(error) => parse::source_error(file, &error),
            };
            file.completed = Some(Completed::new(outcome));
            false
        });
    }

    pub(super) fn admit(&mut self, files: &mut [Candidate]) {
        let (profile, root, deadline) = (self.profile, self.root, self.deadline);
        let mut slots = files.len().min(profile.max_candidate_files as usize);
        #[cfg(windows)]
        let mut attempts_left = slots;
        let office = LazyLock::new(|| parse::OfficeRoutes::new(profile));
        let inspect = |file: &mut Candidate| match source_guard::observe(
            &file.file,
            root,
            deadline,
            Access::Metadata,
        ) {
            Ok(guard) => {
                file.guard = Some(guard);
                if file.backend.map(ParserBackend::lane) == Some(WorkerLane::RustOfficeInProcess) {
                    office.plan(file);
                }
                1usize
            }
            Err(error) => {
                file.completed = Some(Completed::new(parse::source_error(file, &error)));
                0
            }
        };
        let mut pending = files.iter_mut().filter(|file| file.completed.is_none());
        while slots != 0 {
            // Even if all checks succeed, no path beyond the quota may be opened.
            let batch: Vec<_> = pending.by_ref().take(slots).collect();
            if batch.is_empty() {
                return;
            }
            #[cfg(windows)]
            let batch = {
                let mut batch = batch;
                if profile.discovery.allows_cloud_downloads() {
                    self.prepare_cloud_files(&mut batch, &mut attempts_left);
                }
                batch
            };
            if batch.len() >= 8 && Instant::now() < deadline {
                // Verification can run serially even if the optional pool cannot start.
                let _ = self.prepare_pool(batch.len());
            }
            slots -= match &self.pool {
                Some(pool) => pool.install(|| batch.into_par_iter().map(inspect).sum::<usize>()),
                None => batch.into_iter().map(inspect).sum::<usize>(),
            };
        }
        for file in pending {
            file.completed = Some(Completed::new(Outcome::Omitted(reason::CANDIDATE_LIMIT)));
        }
    }

    pub fn scan(
        &mut self,
        files: &mut [Candidate],
        cache: &mut ScanCache,
        pdf_identity: Option<&str>,
    ) -> Result<(), ReportError> {
        #[cfg(test)]
        SCAN_CALLS.with(|calls| calls.set(calls.get() + 1));
        self.run_waves(files, cache, pdf_identity, None)?;
        Ok(())
    }

    // 摘录和审计读取完结果后，只能结算一次。先原生结果后 OCR，命中仅刷新实际使用的记录。
    // 消耗调度器可保证提交缓存前释放线程池和 PDF 子进程。
    pub fn finish(
        self,
        files: Vec<Candidate>,
        snapshot: Option<CacheSnapshot>,
    ) -> (CacheBatch, Vec<RefillRoundAudit>) {
        let mut batch = CacheBatch {
            snapshot,
            ..CacheBatch::default()
        };
        for completed in files
            .into_iter()
            .flat_map(|file| [file.completed, file.ocr.map(|ocr| *ocr)])
            .flatten()
        {
            let (false, Some(query)) = (completed.reused, completed.query) else {
                continue;
            };
            match completed.outcome {
                Outcome::Parsed {
                    result,
                    source_sha256,
                    ..
                } => batch.parsed.push(CachedParse {
                    query,
                    result: *result,
                    source_sha256,
                    pdf_observation: completed.pdf.and_then(|pdf| pdf.into_observation()),
                }),
                Outcome::Negative(kind) => {
                    if let Some(evidence) = completed.pdf.and_then(|pdf| pdf.into_negative(kind)) {
                        batch.negatives.push(CachedNegative { query, evidence });
                    }
                }
                Outcome::Failed { .. } | Outcome::Omitted(_) => {}
            }
        }
        batch.hits = self.hits.into_used();
        (batch, self.rounds)
    }

    pub(super) fn discard_replay(&mut self, untouched: bool) {
        let mut fresh = Self::new(self.root, self.profile, self.deadline, self.pdf_path);
        fresh.pool = self.pool.take();
        if untouched && self.pdf_lookup_count == 0 {
            fresh.hits = std::mem::take(&mut self.hits);
        }
        *self = fresh;
    }

    pub(super) fn run_waves(
        &mut self,
        files: &mut [Candidate],
        cache: &mut ScanCache,
        pdf_identity: Option<&str>,
        replay: Option<&HashSet<&CacheKey>>,
    ) -> Result<bool, ReportError> {
        let full_window = self.profile.parse.pdf.max_pages;
        for wave in 0..=REFILL_ROUNDS {
            let mut work = Vec::new();
            let mut reserved = 0;
            let mut later_pdf = false;
            if Instant::now() >= self.deadline {
                break;
            }
            for (index, candidate) in files.iter().enumerate() {
                if candidate.completed.is_some() {
                    continue;
                }
                let backend = candidate.backend.expect("unfinished source has a parser");
                let pages = if backend == PDF {
                    let Some(pages) = reserve_pages(&mut self.page_slots_left, full_window, wave)
                    else {
                        later_pdf = true;
                        continue;
                    };
                    reserved += pages;
                    pages
                } else {
                    0
                };
                work.push(Work {
                    index,
                    body: parse::query(candidate, backend, self.profile, pages, pdf_identity),
                    inspection: None,
                });
            }
            if work.is_empty() {
                if !later_pdf {
                    break;
                }
                continue;
            }
            let pdf_in_wave = work
                .iter()
                .filter(|item| item.body.pdf_window.is_some())
                .count() as u64;
            if pdf_in_wave > self.extraction_slots_left {
                for item in work
                    .iter_mut()
                    .filter(|item| item.body.pdf_window.is_some())
                {
                    item.inspection = Some(parse::inspection_query(&item.body));
                }
            }
            let queries = work
                .iter()
                .flat_map(|item| std::iter::once(&item.body).chain(&item.inspection));
            self.lookup_count += work.len() as u64;
            self.pdf_lookup_count += pdf_in_wave;
            let hits = cache.lookup(queries.filter(|query| {
                replay.is_none_or(|keys| keys.contains(&query.key))
                    && self.hits.get(&query.key).is_none()
            }))?;
            let incomplete = replay.is_some() && hits.len() != work.len();
            self.hits.extend(hits);
            if incomplete {
                return Ok(false);
            }
            let before_refunds = self.pages_refunded;
            let before_extraction = self.extraction_slots_left;
            if replay.is_some() {
                if !self.replay_wave(&work, files) {
                    return Ok(false);
                }
            } else {
                for item in &work {
                    self.hits
                        .retain_parse(&item.body.key, |result| files[item.index].accepts(result));
                }
                let close_pdf = (!later_pdf || wave == REFILL_ROUNDS)
                    && self.profile.parse.pdf.image_ocr.is_none();
                self.run_wave(&work, files, close_pdf)?;
            }
            if wave > 0 {
                let keys: Vec<_> = work.iter().map(|item| &item.body.key).collect();
                self.rounds.push(refill_round(
                    wave,
                    &keys,
                    reserved,
                    before_extraction - self.extraction_slots_left,
                    self.pages_refunded - before_refunds,
                )?);
            }
            if !later_pdf {
                break;
            }
        }
        for candidate in files
            .iter_mut()
            .filter(|candidate| candidate.completed.is_none())
        {
            let outcome = if Instant::now() >= self.deadline {
                deadline_outcome(candidate)
            } else {
                Outcome::Omitted(reason::PDF_PAGE_LIMIT)
            };
            candidate.completed = Some(Completed::new(outcome));
        }
        if self.profile.parse.pdf.image_ocr.is_some()
            && !self.run_ocr(files, cache, pdf_identity, replay)?
        {
            return Ok(false);
        }
        for client in &mut self.pdf_clients {
            client
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .close();
        }
        Ok(true)
    }

    fn plan_ocr(
        &self,
        files: &[Candidate],
        pdf_identity: Option<&str>,
    ) -> Vec<(usize, Result<CacheQuery, &'static str>)> {
        let settings = self
            .profile
            .parse
            .pdf
            .image_ocr
            .expect("authorized OCR profile");
        let mut files_left = settings.max_files;
        let mut pages_left = settings.max_pages;
        let mut chars_left = char_budget(self.profile).saturating_sub(
            files
                .iter()
                .filter_map(|file| file.result().obtained())
                .map(|(result, _)| result.content.chars().count() as u64)
                .sum(),
        );
        let chars = parse::ocr_char_limit(self.profile);
        let mut plan = Vec::new();
        for (index, file) in files.iter().enumerate() {
            let native = file.result();
            if !matches!(native.outcome, Outcome::Negative(PdfNegativeKind::NoText)) {
                continue;
            }
            let pdf = &native.pdf.as_ref().expect("observed PDF").classification;
            let total_pages = pdf.page_count.expect("observed page count");
            let observations = pdf.page_audit.as_ref().expect("observed PDF pages");
            if !observations.all_pages_are_images(total_pages) {
                continue;
            }
            let pages = pages_left.min(total_pages).min(OCR_PAGES_PER_FILE);
            let reason = if files_left == 0 {
                reason::OCR_FILE_LIMIT
            } else if pages == 0 {
                reason::OCR_PAGE_LIMIT
            } else if chars > chars_left {
                "global_context_budget_exceeded"
            } else {
                let selected = match pages {
                    1 => vec![1],
                    2 => vec![1, total_pages],
                    _ => vec![1, total_pages.div_ceil(2), total_pages],
                };
                plan.push((
                    index,
                    Ok(parse::query_for_window(
                        file,
                        PDF,
                        self.profile,
                        Some(PdfWindow {
                            max_pages: total_pages,
                            policy_version: observations.policy_version.clone(),
                            extract_max_pages: pages,
                            selected_pages: Some(selected),
                        }),
                        pdf_identity,
                    )),
                ));
                files_left -= 1;
                pages_left -= pages;
                chars_left -= chars;
                continue;
            };
            plan.push((index, Err(reason)));
        }
        plan
    }

    fn run_ocr(
        &mut self,
        files: &mut [Candidate],
        cache: &mut ScanCache,
        pdf_identity: Option<&str>,
        replay: Option<&HashSet<&CacheKey>>,
    ) -> Result<bool, ReportError> {
        let plan = self.plan_ocr(files, pdf_identity);
        let queries = plan.iter().filter_map(|(_, action)| action.as_ref().ok());
        if replay.is_some_and(|keys| queries.clone().any(|query| !keys.contains(&query.key))) {
            return Ok(false);
        }
        let count = queries.clone().count();
        if count > 0 {
            self.hits.extend(cache.lookup(queries)?);
            self.lookup_count += count as u64;
        }
        for (index, action) in &plan {
            let file = &mut files[*index];
            let query = match action {
                Ok(query) => query,
                Err(reason) => {
                    file.ocr = Some(Box::new(Completed::new(Outcome::Omitted(reason))));
                    continue;
                }
            };
            let job = Job {
                query,
                extract: true,
                lane: Some(0),
                bytes: 0,
            };
            let cached = read_cached(file, query, true, &mut self.hits, self.root, self.deadline);
            if replay.is_some()
                && !matches!(&cached, Some(result) if matches!(result.outcome, Outcome::Parsed { .. }))
            {
                return Ok(false);
            }
            let mut result = cached.unwrap_or_else(|| self.execute(file, job));
            if let Outcome::Failed { reason, status, .. } = &mut result.outcome {
                *reason = if *status == ParseStatus::Timeout {
                    reason::OCR_TIMEOUT
                } else {
                    reason::OCR_FAILED
                };
            }
            file.ocr = Some(Box::new(result));
        }
        Ok(true)
    }

    fn replay_wave(&mut self, work: &[Work], files: &mut [Candidate]) -> bool {
        let mut budget = WaveBudget {
            extractions: self.extraction_slots_left,
            ..WaveBudget::default()
        };
        for item in work {
            let file = &mut files[item.index];
            let extract = item.body.pdf_window.is_some() && budget.extractions > 0;
            let query = item.query(&self.hits, extract);
            let Some(result) = read_cached(
                file,
                query,
                extract,
                &mut self.hits,
                self.root,
                self.deadline,
            ) else {
                return false;
            };
            if matches!(result.outcome, Outcome::Failed { .. }) {
                return false;
            }
            file.completed = Some(budget.finish(item, result));
        }
        self.settle(budget);
        true
    }

    fn settle(&mut self, budget: WaveBudget) {
        self.extraction_slots_left = budget.extractions;
        self.pages_refunded += budget.refunded;
        self.page_slots_left += budget.refunded;
    }

    fn run_wave(
        &mut self,
        work: &[Work],
        files: &mut [Candidate],
        close_pdf: bool,
    ) -> Result<(), ReportError> {
        if self.pool.is_none()
            && work
                .iter()
                .filter(|item| self.hits.get(&item.body.key).is_none())
                .nth(1)
                .is_some()
        {
            self.prepare_pool(work.len())?;
        }
        let mut hits = std::mem::take(&mut self.hits);
        let (results, budget) = if let Some(pool) = &self.pool {
            pool.in_place_scope_fifo(|scope| {
                self.run_jobs(Some(scope), work, files, &mut hits, close_pdf)
            })
        } else {
            self.run_jobs(None, work, files, &mut hits, close_pdf)
        };
        self.hits = hits;
        self.settle(budget);
        for (index, result) in results {
            files[index].completed = Some(result);
        }
        Ok(())
    }

    fn run_jobs<'scope>(
        &'scope self,
        scope: Option<&rayon::ScopeFifo<'scope>>,
        work: &'scope [Work],
        files: &'scope [Candidate],
        hits: &mut CacheHits,
        close_pdf: bool,
    ) -> (Vec<(usize, Completed)>, WaveBudget) {
        let mut budget = WaveBudget {
            extractions: self.extraction_slots_left,
            ..WaveBudget::default()
        };
        let (mut pdf, mut local): (VecDeque<_>, VecDeque<_>) =
            work.iter().partition(|item| item.body.pdf_window.is_some());
        let mut results = Vec::with_capacity(work.len());
        let (done, completed) = mpsc::channel();
        let limit = self.profile.execution.max_workers as usize;
        let has_pdf = !pdf.is_empty();

        loop {
            let free_lane = budget.lanes.iter().position(|busy| !busy);
            let idle_workers: [bool; PDF_LANES] = std::array::from_fn(|lane| {
                if !has_pdf || budget.lanes[lane] {
                    return false;
                }
                let mut client = self.client(lane);
                if close_pdf && pdf.is_empty() {
                    client.close();
                }
                client.is_running()
            });
            let plan = |item: &'scope Work, extract, lane| {
                let query = item.query(hits, extract);
                let cached = hits.get(&query.key).is_some();
                let bytes = if cached {
                    0
                } else {
                    self.estimated_bytes(&files[item.index])
                };
                let job = Job {
                    query,
                    extract,
                    lane,
                    bytes,
                };
                budget
                    .can_start(job, cached, limit, &idle_workers, parent_working_set)
                    .then_some((item, job, cached))
            };
            let next = pdf
                .front()
                .and_then(|&item| plan(item, budget.extractions > 0, free_lane))
                .or_else(|| local.front().and_then(|&item| plan(item, false, None)));
            if let Some((item, job, cached)) = next {
                if job.query.pdf_window.is_some() {
                    pdf.pop_front();
                } else {
                    local.pop_front();
                }
                let file = &files[item.index];
                if let Some(scope) = scope.filter(|_| !cached && Instant::now() < self.deadline) {
                    budget.reserve(job);
                    let done = done.clone();
                    scope.spawn_fifo(move |_| {
                        let result = catch_unwind(AssertUnwindSafe(|| self.execute(file, job)))
                            .unwrap_or_else(|_| Completed {
                                attempted: true,
                                ..Completed::new(parse::failed(
                                    file,
                                    ErrorCode::ParserFailed,
                                    "parser task panicked".into(),
                                    true,
                                ))
                            });
                        let _ = done.send((item, job, result));
                    });
                    continue;
                }
                let result =
                    read_cached(file, job.query, job.extract, hits, self.root, self.deadline)
                        .unwrap_or_else(|| self.execute(file, job));
                results.push((item.index, budget.finish(item, result)));
            } else if budget.active != 0 {
                let (item, job, result) = completed.recv().expect("scoped parser task completed");
                budget.release(job);
                results.push((item.index, budget.finish(item, result)));
            } else if idle_workers.contains(&true) && (!pdf.is_empty() || !local.is_empty()) {
                // Retire idle processes so one large operation can use its full allowance.
                for lane in 0..self.pdf_clients.len() {
                    self.client(lane).close();
                }
            } else {
                break;
            }
        }
        (results, budget)
    }

    fn client(&self, lane: usize) -> MutexGuard<'_, PdfClient> {
        self.pdf_clients[lane]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn execute(&self, file: &Candidate, job: Job<'_>) -> Completed {
        if Instant::now() >= self.deadline {
            return Completed::new(deadline_outcome(file));
        }
        let mut client = job.lane.map(|lane| self.client(lane));
        parse::run(
            file,
            job.query,
            self.root,
            self.profile,
            self.deadline,
            client.as_deref_mut().map(|client| (client, job.extract)),
        )
    }

    fn estimated_bytes(&self, file: &Candidate) -> u64 {
        let size = file.file.size_bytes;
        match file.backend.expect("admitted source has a parser") {
            ParserBackend::LightTextV2 => {
                let text = &self.profile.parse.text;
                let window = if file.file.extension == ".log" {
                    text.read_tail_bytes
                } else {
                    text.read_head_bytes
                };
                size.min(window)
                    .min(daily_parsers::text::MAX_TEXT_WINDOW_BYTES)
                    .saturating_mul(4)
                    + 512 * 1024
            }
            // A resident PDF worker includes PDFium and its supporting processes.
            PDF => size.min(16 * MIB) + PDF_WORKING_SET,
            _ => size.saturating_mul(6).clamp(4 * MIB, 32 * MIB),
        }
    }
}

fn parent_working_set() -> u64 {
    #[cfg(windows)]
    {
        use std::mem::size_of_val;
        use windows_sys::Win32::System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::GetCurrentProcess,
        };
        let mut memory = PROCESS_MEMORY_COUNTERS::default();
        let ok = unsafe {
            K32GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut memory,
                size_of_val(&memory) as u32,
            )
        };
        if ok != 0 {
            return memory.WorkingSetSize as u64;
        }
    }
    12 * MIB
}

fn cached_pdf(
    pages: u64,
    observation: Option<PdfObservation>,
    diagnostic: Option<daily_parsers::contract::WorkerDiagnostic>,
    extract: bool,
) -> PdfScan {
    let status = match &observation {
        None => ClassifyStatus::Error,
        Some(observed) if observed.has_text() => ClassifyStatus::TextInParseWindow,
        Some(_) => ClassifyStatus::NoTextInParseWindow,
    };
    let (page_count, page_audit) =
        observation.map_or((None, None), |obs| (Some(obs.page_count), Some(obs.pages)));
    PdfScan {
        classification: ClassifyResult {
            status,
            page_count,
            result_examined_pages: page_audit
                .as_ref()
                .map(|audit| audit.checked_pages.len() as u64),
            page_audit,
            diagnostic,
        },
        charged_pages: pages,
        extraction_slot: extract && status == ClassifyStatus::TextInParseWindow,
        requests: 0,
        document_opens: 0,
        page_reads: 0,
    }
}

fn read_cached(
    file: &Candidate,
    query: &CacheQuery,
    extract: bool,
    hits: &mut CacheHits,
    root: &Path,
    deadline: Instant,
) -> Option<Completed> {
    let value = hits.take_for_scan(query)?;
    if let Err(error) = parse::verify_source(file, root, deadline, Access::CachedRead) {
        hits.discard(&query.key);
        return Some(Completed::new(parse::source_error(file, &error)));
    }
    let window = query.pdf_window.as_ref();
    let (outcome, observation, diagnostic) = match value {
        CacheValue::Parsed(mut cached) => {
            if !file.accepts(&cached.result) {
                hits.discard(&query.key);
                return None;
            }
            cached.result.file_path.clone_from(&file.file.path);
            (
                Outcome::Parsed {
                    result: cached.result,
                    source_sha256: cached.source_sha256,
                    inspection_only: window.is_some() && !extract,
                },
                cached.observation,
                None,
            )
        }
        CacheValue::Negative(negative) => {
            let outcome = Outcome::Negative(negative.kind());
            match negative {
                PdfNegative::NoText(observation) => (outcome, Some(observation), None),
                PdfNegative::Damaged(mut diagnostic)
                | PdfNegative::PasswordProtected(mut diagnostic) => {
                    diagnostic.file_path = Some(file.file.path.clone());
                    (outcome, None, Some(diagnostic))
                }
            }
        }
    };
    Some(Completed {
        query: Some(query.clone()),
        reused: true,
        pdf: window.map(|window| {
            Box::new(cached_pdf(
                window.max_pages,
                observation,
                diagnostic,
                extract,
            ))
        }),
        ..Completed::new(outcome)
    })
}

#[derive(Clone, Copy)]
struct Job<'a> {
    query: &'a CacheQuery,
    extract: bool,
    lane: Option<usize>,
    bytes: u64,
}

struct Work {
    index: usize,
    body: CacheQuery,
    inspection: Option<CacheQuery>,
}

impl Work {
    fn query(&self, hits: &CacheHits, extract: bool) -> &CacheQuery {
        self.inspection
            .as_ref()
            .filter(|inspection| {
                !extract
                    && !matches!(hits.get(&self.body.key), Some(CacheValue::Negative(_)))
                    && (matches!(hits.get(&inspection.key), Some(CacheValue::Parsed(_)))
                        || hits.get(&self.body.key).is_none())
            })
            .unwrap_or(&self.body)
    }
}

#[derive(Default)]
struct WaveBudget {
    extractions: u64,
    held: u64,
    refunded: u64,
    active: usize,
    lanes: [bool; PDF_LANES],
    bytes: u64,
}

impl WaveBudget {
    fn can_start(
        &self,
        job: Job<'_>,
        cached: bool,
        limit: usize,
        idle_workers: &[bool; PDF_LANES],
        working_set: impl FnOnce() -> u64,
    ) -> bool {
        // 等在途提取结算后再决定下一份 PDF 是否只能分类，缓存同样服从此顺序。
        if self.active == limit || (job.extract && self.held >= self.extractions) {
            return false;
        }
        if cached {
            return true;
        }
        if job.query.pdf_window.is_some() && job.lane.is_none() {
            return false;
        }
        let resident =
            idle_workers.iter().filter(|&&running| running).count() as u64 * PDF_WORKING_SET;
        if self.active == 0 && resident == 0 {
            return true;
        }
        // 本次估计已包含复用的 PDF 进程，其他空闲进程仍占用内存。
        let reused = if job.lane.is_some_and(|lane| idle_workers[lane]) {
            PDF_WORKING_SET
        } else {
            0
        };
        working_set() + self.bytes + resident + job.bytes - reused <= WORKING_SET_LIMIT
    }

    fn reserve(&mut self, job: Job<'_>) {
        self.active += 1;
        self.held += u64::from(job.extract);
        self.bytes += job.bytes;
        if let Some(lane) = job.lane {
            self.lanes[lane] = true;
        }
    }

    fn release(&mut self, job: Job<'_>) {
        self.active -= 1;
        self.held -= u64::from(job.extract);
        self.bytes -= job.bytes;
        if let Some(lane) = job.lane {
            self.lanes[lane] = false;
        }
    }

    fn finish(&mut self, item: &Work, mut result: Completed) -> Completed {
        if let Some(window) = &item.body.pdf_window {
            let pages = window.max_pages;
            let Some(pdf) = &result.pdf else {
                if !result.attempted {
                    self.refunded += pages;
                }
                return result;
            };
            let used = match (&result.outcome, pdf.classification.status) {
                (
                    Outcome::Negative(PdfNegativeKind::InvalidPdf | PdfNegativeKind::Protected),
                    _,
                ) => 0,
                (_, ClassifyStatus::TextInParseWindow | ClassifyStatus::NoTextInParseWindow) => {
                    pdf.classification.result_examined_pages.unwrap_or(pages)
                }
                _ => pages,
            };
            self.refunded += pages.saturating_sub(used);
            self.extractions -= u64::from(pdf.extraction_slot);
            if let (Outcome::Negative(_), Some(query)) = (&result.outcome, &mut result.query) {
                if query.key.profile_hash != item.body.key.profile_hash {
                    query
                        .key
                        .profile_hash
                        .clone_from(&item.body.key.profile_hash);
                }
            }
        }
        result
    }
}

fn reserve_pages(left: &mut u64, full_window: u64, wave: u64) -> Option<u64> {
    if *left == 0 || (wave == 0 && *left < full_window) {
        return None;
    }
    let pages = (*left).min(full_window);
    *left -= pages;
    Some(pages)
}

fn refill_round(
    round: u64,
    keys: &[impl serde::Serialize],
    pages: u64,
    extractions: u64,
    refund: u64,
) -> Result<RefillRoundAudit, ReportError> {
    Ok(RefillRoundAudit {
        round,
        planned_source_count: keys.len() as u64,
        plan_sha256: digest(&serde_json::to_vec(keys)?),
        candidate_slots_used: keys.len() as u64,
        classification_pages_held: pages,
        extraction_slots_used: extractions,
        reserved_chars: 0,
        refunded_chars: 0,
        refunded_classification_pages: refund,
    })
}

fn deadline_outcome(file: &Candidate) -> Outcome {
    parse::failed(
        file,
        ErrorCode::StageDeadlineExhausted,
        "scan dispatch deadline reached".into(),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pdf_work() -> Work {
        Work {
            index: 0,
            body: CacheQuery {
                key: CacheKey {
                    file_id: "01.pdf".into(),
                    source_guard: "guard".into(),
                    profile_hash: "a".repeat(64),
                },
                pdf_window: Some(PdfWindow {
                    max_pages: 2,
                    policy_version: "pdf_text_presence_v2".into(),
                    extract_max_pages: 2,
                    selected_pages: None,
                }),
            },
            inspection: None,
        }
    }

    #[test]
    fn admission_counts_idle_processes_once_and_keeps_a_route_for_large_files() {
        let work = pdf_work();
        let budget = WaveBudget::default();
        let job = Job {
            query: &work.body,
            extract: false,
            lane: Some(0),
            bytes: PDF_WORKING_SET + MIB,
        };
        let threshold = WORKING_SET_LIMIT - PDF_WORKING_SET - job.bytes;
        for (additional, permitted) in [(0, true), (1, false)] {
            assert_eq!(
                budget.can_start(job, false, 1, &[true, true], || threshold + additional),
                permitted
            );
        }
        // 首个任务独占进程时允许超出目标，否则大文件会永远留在队首。
        let large = Job {
            bytes: WORKING_SET_LIMIT + 1,
            ..job
        };
        assert!(budget.can_start(large, false, 1, &[false, false], || panic!("no pressure")));
        assert!(!budget.can_start(large, false, 1, &[false, true], || 0));
    }

    #[test]
    fn cache_bypasses_pdf_lane_and_memory_but_obeys_the_concurrency_limit() {
        let work = pdf_work();
        let budget = WaveBudget {
            active: 2,
            lanes: [true, true],
            bytes: WORKING_SET_LIMIT,
            ..WaveBudget::default()
        };
        let job = Job {
            query: &work.body,
            extract: false,
            lane: None,
            bytes: 0,
        };
        for (cached, limit, permitted) in [(false, 3, false), (true, 3, true), (true, 2, false)] {
            assert_eq!(
                budget.can_start(job, cached, limit, &[false, false], || panic!(
                    "unnecessary probe"
                )),
                permitted
            );
        }
    }

    #[test]
    fn out_of_order_completion_releases_only_its_own_resources() {
        let work = pdf_work();
        let local_query = CacheQuery {
            key: work.body.key.clone(),
            pdf_window: None,
        };
        let pdf = Job {
            query: &work.body,
            extract: true,
            lane: Some(0),
            bytes: PDF_WORKING_SET,
        };
        let local = Job {
            query: &local_query,
            extract: false,
            lane: None,
            bytes: MIB,
        };
        let mut budget = WaveBudget {
            extractions: 1,
            ..WaveBudget::default()
        };
        let next = Job {
            lane: Some(1),
            ..pdf
        };
        let idle = [false, false];

        budget.reserve(pdf);
        assert!(!budget.can_start(next, true, 3, &idle, || 0));
        let threshold = WORKING_SET_LIMIT - pdf.bytes - local.bytes;
        assert!(budget.can_start(local, false, 3, &idle, || threshold));
        assert!(!budget.can_start(local, false, 3, &idle, || threshold + 1));
        budget.reserve(local);
        budget.release(local);
        assert_eq!(
            (budget.active, budget.held, budget.bytes),
            (1, 1, pdf.bytes)
        );
        assert_eq!(budget.lanes, [true, false]);
        assert!(!budget.can_start(next, false, 3, &idle, || 0));
        budget.release(pdf);
        budget.finish(&work, Completed::new(Outcome::Omitted("not dispatched")));
        assert_eq!((budget.active, budget.held, budget.bytes), (0, 0, 0));
        assert_eq!(budget.lanes, [false, false]);
        assert_eq!((budget.extractions, budget.refunded), (1, 2));
        assert!(budget.can_start(next, false, 3, &idle, || 0));

        budget.reserve(next);
        let mut result = cached_pdf(2, None, None, false);
        result.classification.status = ClassifyStatus::TextInParseWindow;
        result.extraction_slot = true;
        budget.release(next);
        budget.finish(
            &work,
            Completed {
                pdf: Some(Box::new(result)),
                attempted: true,
                ..Completed::new(Outcome::Omitted("already extracted"))
            },
        );
        assert_eq!(budget.extractions, 0);
        assert!(budget.can_start(
            Job {
                extract: false,
                ..pdf
            },
            false,
            1,
            &idle,
            || 0
        ));
    }

    #[test]
    fn unknown_dispatch_does_not_return_pages_even_with_zero_confirmed_writes() {
        let work = pdf_work();
        let mut unknown = cached_pdf(2, None, None, false);
        unknown.classification.status = ClassifyStatus::Unknown;
        for pdf in [None, Some(Box::new(unknown))] {
            let mut budget = WaveBudget::default();
            let outcome = Outcome::Failed {
                status: ParseStatus::Timeout,
                reason: "parser_timeout",
                diagnostic: daily_parsers::contract::WorkerDiagnostic {
                    error_code: "PARSER_TIMEOUT".into(),
                    message: "timeout".into(),
                    retryable: true,
                    stage: "parse".into(),
                    file_path: None,
                    backend: None,
                },
            };
            budget.finish(
                &work,
                Completed {
                    pdf,
                    attempted: true,
                    ..Completed::new(outcome)
                },
            );
            assert_eq!(budget.refunded, 0);
        }
    }
}
