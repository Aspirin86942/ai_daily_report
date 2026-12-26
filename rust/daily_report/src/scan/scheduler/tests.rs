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
