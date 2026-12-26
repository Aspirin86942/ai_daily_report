use super::*;
use daily_parsers::contract::{
    ContentUnit, ContentUnitKind, ParsedContentAudit, ParserBackend, PdfPageObservation,
    SourceRange, SourceRangeUnit,
};
use daily_parsers::contract::{ParseResult, PdfPageAudit, WorkerDiagnostic};
use std::{fs, time::Duration};

fn parsed_value<'a>(hits: &'a CacheHits, key: &CacheKey) -> &'a ParseValue {
    match hits.get(key).unwrap() {
        CacheValue::Parsed(value) => value,
        CacheValue::Negative(_) => panic!("expected a parsed result"),
    }
}

const TODAY: i64 = 1_800_000_000_000;
const TOMORROW: i64 = TODAY + 86_400_000;

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn open(dir: &Path) -> ScanCache {
    ScanCache::open(dir, deadline()).unwrap()
}

fn key(file_id: &str) -> CacheKey {
    CacheKey {
        file_id: file_id.to_owned(),
        source_guard: "source-guard".into(),
        profile_hash: "a".repeat(64),
    }
}

fn window() -> PdfWindow {
    PdfWindow {
        max_pages: 3,
        policy_version: "pdf_text_presence_v2".into(),
        extract_max_pages: 2,
        selected_pages: None,
    }
}

fn observation(checked: &[u64], last_has_text: bool) -> PdfObservation {
    PdfObservation {
        page_count: 5,
        pages: PdfPageAudit {
            policy_version: window().policy_version,
            checked_pages: checked.to_vec(),
            observations: Some(
                checked
                    .iter()
                    .enumerate()
                    .map(|(index, page)| PdfPageObservation {
                        page: *page,
                        has_text: last_has_text && index + 1 == checked.len(),
                        has_image: None,
                    })
                    .collect(),
            ),
        },
    }
}

fn parsed(dir: &Path, key: CacheKey, content: &str, pdf: bool) -> CachedParse {
    let (backend, extension, unit, start) = if pdf {
        (
            ParserBackend::RustPdfiumV3,
            ".pdf",
            SourceRangeUnit::PdfPage,
            2,
        )
    } else {
        (
            ParserBackend::RustOfficeOxideV2,
            ".docx",
            SourceRangeUnit::Paragraph,
            1,
        )
    };
    let range = SourceRange::new(unit, start, start + 1, None);
    let chars = content.chars().count() as u64;
    CachedParse {
        result: ParseResult {
            file_path: dir
                .join(format!("{}{extension}", key.file_id))
                .to_string_lossy()
                .into_owned(),
            file_type: extension.into(),
            content: content.into(),
            evidence_audit: Some(ParsedContentAudit {
                read_ranges: Some(vec![range.clone()]),
                content_units: Some(vec![ContentUnit {
                    unit_id: "u1".into(),
                    kind: ContentUnitKind::Text,
                    text_start: 0,
                    text_end: chars,
                    ranges: vec![range],
                }]),
                usable_chars: Some(chars),
                ..ParsedContentAudit::default()
            }),
            parser_backend: backend,
            worker_lane: backend.lane(),
            truncated: false,
            duration_ms: 3,
            observed_source_version: key.source_guard.clone(),
        },
        query: CacheQuery {
            key,
            pdf_window: pdf.then(window),
        },
        source_sha256: "b".repeat(64),
        pdf_observation: pdf.then(|| observation(&[1, 2], true)),
    }
}

fn negative(key: CacheKey, evidence: PdfNegative) -> CachedNegative {
    CachedNegative {
        query: CacheQuery {
            key,
            pdf_window: Some(window()),
        },
        evidence,
    }
}

fn no_text() -> PdfNegative {
    PdfNegative::NoText(observation(&[1, 2, 5], false))
}

fn native_error(code: &str, message: &str, retryable: bool) -> WorkerDiagnostic {
    WorkerDiagnostic {
        error_code: code.into(),
        message: message.into(),
        retryable,
        stage: "parse".into(),
        file_path: None,
        backend: Some("rust_pdfium_v3".into()),
    }
}

fn snapshot(references: Vec<CacheReference>) -> CacheSnapshot {
    CacheSnapshot {
        key: "c".repeat(64),
        manifest: [
            1u64.to_le_bytes().as_slice(),
            br#"{"ordered":[1,2],"complete":true}"#,
        ]
        .concat(),
        references,
    }
}

fn lookup_snapshot(
    cache: &mut ScanCache,
    snapshot: &CacheSnapshot,
    hits: &CacheHits,
) -> Result<Option<u64>, ReportError> {
    let Some(stored) = cache.read_snapshot(&snapshot.key)? else {
        return Ok(None);
    };
    let expected = snapshot.references.iter().map(|reference| {
        (
            reference.key(),
            matches!(reference, CacheReference::Parse(_)),
        )
    });
    if stored.manifest.get(8..) == snapshot.manifest.get(8..)
        && cache.accept_snapshot(&snapshot.key, &stored, hits, expected)?
    {
        Ok(Some(stored.origin))
    } else {
        Ok(None)
    }
}

fn direct(dir: &Path) -> Connection {
    let connection = Connection::open(dir.join(CACHE_FILENAME)).unwrap();
    connection
        .set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )
        .unwrap();
    connection
}

fn wal_commits(dir: &Path) -> usize {
    let wal = fs::read(dir.join(format!("{CACHE_FILENAME}-wal"))).unwrap();
    assert!(wal.len() >= 32);
    let number = |bytes: &[u8]| u32::from_be_bytes(bytes.try_into().unwrap());
    assert!(matches!(number(&wal[..4]), 0x377f_0682 | 0x377f_0683));
    let size = number(&wal[8..12]) as usize;
    wal[32..]
        .chunks_exact(24 + size)
        .filter(|frame| frame[8..16] == wal[16..24] && number(&frame[4..8]) != 0)
        .count()
}

#[test]
fn actual_wal_commits_cold_same_day_and_cross_day() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let office = parsed(dir, key("office"), "Amount 123", false);
    let pdf = parsed(dir, key("pdf"), "Page 2", true);
    let blank = negative(key("blank"), no_text());
    let bad = negative(
        key("bad"),
        PdfNegative::Damaged(native_error("PARSER_FAILED", "FPDF_ERR_FORMAT", false)),
    );
    let protected = negative(
        key("password"),
        PdfNegative::PasswordProtected(native_error("PDF_PROTECTED", "FPDF_ERR_PASSWORD", false)),
    );
    let queries = [
        office.query.clone(),
        pdf.query.clone(),
        blank.query.clone(),
        bad.query.clone(),
        protected.query.clone(),
    ];
    let manifest = snapshot(vec![
        CacheReference::Parse(office.query.key.clone()),
        CacheReference::Negative(blank.query.key.clone()),
        CacheReference::Parse(pdf.query.key.clone()),
        CacheReference::Negative(bad.query.key.clone()),
        CacheReference::Negative(protected.query.key.clone()),
    ]);
    let first = open(dir);
    assert!(first.lookup(&queries).unwrap().entries.is_empty());
    first
        .commit_at(
            CacheBatch {
                parsed: vec![office, pdf],
                negatives: vec![blank, bad, protected],
                snapshot: Some(manifest.clone()),
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    assert_eq!(wal_commits(dir), 1);
    ScanCache::check(dir, deadline()).unwrap();

    let mut warm = open(dir);
    assert!(warm
        .connection
        .as_ref()
        .unwrap()
        .is_readonly("main")
        .unwrap());
    let mut hits = warm.lookup(&queries[..2]).unwrap();
    hits.extend(warm.lookup(&queries[2..]).unwrap());
    assert_eq!(hits.entries.values().filter(|hit| hit.parsed).count(), 2);
    assert_eq!(hits.entries.values().filter(|hit| !hit.parsed).count(), 3);
    assert_eq!(
        parsed_value(&hits, &key("office")).source_sha256,
        "b".repeat(64)
    );
    assert_eq!(
        parsed_value(&hits, &key("pdf"))
            .observation
            .clone()
            .unwrap(),
        observation(&[1, 2], true)
    );
    assert_eq!(
        lookup_snapshot(&mut warm, &manifest, &hits).unwrap(),
        Some(1)
    );
    let mut partial = manifest.clone();
    partial.references.pop();
    assert_eq!(lookup_snapshot(&mut warm, &partial, &hits).unwrap(), None);
    warm.commit_at(
        CacheBatch {
            hits,
            ..CacheBatch::default()
        },
        TODAY,
    )
    .unwrap();
    assert_eq!(wal_commits(dir), 1);

    let mut next = open(dir);
    let hits = next.lookup(&queries).unwrap();
    assert_eq!(
        lookup_snapshot(&mut next, &manifest, &hits).unwrap(),
        Some(1)
    );
    next.commit_at(
        CacheBatch {
            hits,
            ..CacheBatch::default()
        },
        TOMORROW,
    )
    .unwrap();
    assert_eq!(wal_commits(dir), 2);
    let sql = direct(dir);
    for table in ["parse_cache", "pdf_negative_cache", "scan_snapshots"] {
        let minimum: i64 = sql
            .query_row(
                &format!("SELECT min(last_access_day) FROM {table}"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(minimum, TOMORROW.div_euclid(86_400_000));
    }
}

#[test]
fn scanner_build_context_uses_real_cache_and_rechecks_replaced_source() {
    use crate::scan::{ScanRequest, Scanner, ScannerConfig};
    use daily_parsers::settings::EngineStatus;
    use std::{fs::FileTimes, time::UNIX_EPOCH};

    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let cache = temp.path().join("cache");
    fs::create_dir(&work).unwrap();
    fs::create_dir(&cache).unwrap();
    let report = cache.join("reports.sqlite3");
    fs::write(&report, b"separate synthetic report store").unwrap();
    let file = work.join("review.md");
    let json = work.join("status.json");
    let stamp = UNIX_EPOCH + Duration::new(1_795_113_000, 123_456_700);
    let write = |path: &Path, text: &str| {
        fs::write(path, text).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(stamp))
            .unwrap();
    };
    write(&file, "# Review\nApprove amount 125 first.\n");
    write(&json, r#"{"state":"pending"}"#);
    let scanner = Scanner::open(ScannerConfig {
        work_dir: work.clone(),
        scan_db_path: cache.join(CACHE_FILENAME),
        scanner_settings: serde_json::from_value(serde_json::json!({"max_workers": 1})).unwrap(),
        pdf_worker_path: temp.path().join("unused.exe"),
    })
    .unwrap();
    let utc = chrono::DateTime::<chrono::Utc>::from(stamp);
    let target = utc.with_timezone(&crate::types::shanghai()).date_naive();
    let request = ScanRequest {
        start_date: target,
        end_date: target,
        utc_window: None,
    };

    let cold = scanner.build_context(&request).unwrap();
    assert_eq!(cold.status, EngineStatus::Ok, "{:?}", cold.warnings);
    assert_eq!(cold.stats.parse_attempt_count, 2);
    let sql = direct(&cache);
    assert_eq!(
        sql.query_row(
            "SELECT count(*) FROM parse_cache WHERE content_text <> ''",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
    assert_eq!(wal_commits(&cache), 1);
    let expected_modified =
        chrono::DateTime::<chrono::Utc>::from(fs::metadata(&file).unwrap().modified().unwrap());
    let report_source = |run: &crate::scan::ScanResult| {
        let source = run
            .files
            .iter()
            .find(|source| source.relative_path == "review.md")
            .unwrap();
        assert_eq!(source.modified_at_utc, expected_modified.to_rfc3339());
        (source.excerpt.text.clone(), source.raw_sha256.clone())
    };

    let warm = scanner.build_context(&request).unwrap();
    let metrics = &warm.stats;
    assert!(metrics.snapshot_hit);
    assert_eq!(metrics.parse_attempt_count, 0);
    assert_eq!(report_source(&warm), report_source(&cold));
    assert_eq!(wal_commits(&cache), 1);

    write(&file, "# Review\nApprove amount 225 first.\n");
    let updated = scanner.build_context(&request).unwrap();
    assert_eq!(updated.stats.parse_attempt_count, 1);
    let (text, source_sha256) = report_source(&updated);
    assert!(text.contains("225"));
    assert_ne!(source_sha256, report_source(&warm).1);
    assert_eq!(wal_commits(&cache), 2);
    assert_eq!(
        fs::read(report).unwrap(),
        b"separate synthetic report store"
    );
}

#[test]
fn all_hit_without_snapshot_stays_read_only_across_batch_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let records: Vec<_> = (0..520)
        .map(|index| parsed(dir, key(&index.to_string()), "bounded", false))
        .collect();
    let queries: Vec<_> = records.iter().map(|item| item.query.clone()).collect();
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: records,
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    assert_eq!(wal_commits(dir), 1);
    let mut warm = open(dir);
    let hits = warm.lookup(&queries).unwrap();
    assert_eq!(hits.entries.values().filter(|hit| hit.parsed).count(), 520);
    let snapshot = snapshot(vec![CacheReference::Parse(queries[0].key.clone())]);
    assert_eq!(lookup_snapshot(&mut warm, &snapshot, &hits).unwrap(), None);
    warm.commit_at(
        CacheBatch {
            hits,
            snapshot: Some(snapshot),
            ..CacheBatch::default()
        },
        TODAY,
    )
    .unwrap();
    assert_eq!(wal_commits(dir), 1);
    assert_eq!(
        direct(dir)
            .query_row("SELECT count(*) FROM scan_snapshots", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn scan_touches_only_accepted_results_not_alternate_or_discarded_keys() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let keys = ["body", "inspection", "denied"].map(|name| negative(key(name), no_text()));
    let queries = keys.each_ref().map(|entry| entry.query.clone());
    open(dir)
        .commit_at(
            CacheBatch {
                negatives: keys.into(),
                ..Default::default()
            },
            TODAY,
        )
        .unwrap();
    let cache = open(dir);
    let mut hits = cache.lookup(&queries).unwrap();
    assert!(hits.take_for_scan(&queries[0]).is_some());
    assert!(hits.take_for_scan(&queries[2]).is_some());
    hits.discard(&queries[2].key);
    let used = hits.into_used();
    assert_eq!(used.len(), 1);
    assert!(used
        .proof(&CacheReference::Negative(queries[0].key.clone()))
        .is_some());
    cache
        .commit_at(
            CacheBatch {
                hits: used,
                ..Default::default()
            },
            TOMORROW,
        )
        .unwrap();
    let db = direct(dir);
    let day = |name: &str| {
        db.query_row(
            "SELECT last_access_day FROM pdf_negative_cache WHERE file_id=?1",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(day("body"), TOMORROW.div_euclid(86_400_000));
    for name in ["inspection", "denied"] {
        assert_eq!(day(name), TODAY.div_euclid(86_400_000));
    }
}

#[test]
fn v4_character_limit_counts_unicode_scalars_and_rejects_overflow_atomically() {
    use crate::scan::config::MAX_PARSED_FILE_CHARS;
    let temp = tempfile::tempdir().unwrap();
    let text = "𠮷".repeat(MAX_PARSED_FILE_CHARS as usize);
    let valid = || parsed(temp.path(), key("exact"), &text, false);
    let extra = parsed(temp.path(), key("overflow"), &format!("{text}a"), false);
    let query = valid().query;
    let batch = |parsed| CacheBatch {
        parsed,
        ..CacheBatch::default()
    };
    let failed = open(temp.path())
        .commit(batch(vec![valid(), extra]))
        .unwrap_err();
    assert_eq!(failed.code, "SCAN_CACHE_INVALID");
    assert!(!temp.path().join(CACHE_FILENAME).exists());
    open(temp.path()).commit(batch(vec![valid()])).unwrap();
    let hits = open(temp.path()).lookup([&query]).unwrap();
    assert_eq!(parsed_value(&hits, &query.key).result.content, text);
}

#[test]
fn office_admission_cache_requires_the_original_suffix_and_detected_backend() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let example = || {
        let mut row = parsed(dir, key("office"), "invoice", false);
        row.result.file_type = ".xls".into();
        row.result.file_path = dir.join("office.xls").to_string_lossy().into_owned();
        row.result.evidence_audit.as_mut().unwrap().detected_format = Some("docx".into());
        row
    };
    let accepted = example();
    let query = accepted.query.clone();
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: vec![accepted],
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    let hits = open(dir).lookup([&query]).unwrap();
    let stored = &parsed_value(&hits, &query.key).result;
    assert_eq!(stored.file_type, ".xls");
    assert_eq!(stored.parser_backend, ParserBackend::RustOfficeOxideV2);
    assert_eq!(stored.detected_format(), Some("docx"));
    for format in [None, Some("pdf"), Some("text"), Some("xlsx"), Some("xlsm")] {
        let mut row = example();
        row.result.evidence_audit.as_mut().unwrap().detected_format = format.map(str::to_owned);
        assert!(EncodedEntry::parsed(row).is_err(), "{format:?}");
    }
    for extension in [".pdf", ".csv", ".txt"] {
        let mut row = example();
        row.result.file_type = extension.into();
        row.result.file_path = format!("office{extension}");
        assert!(EncodedEntry::parsed(row).is_err(), "{extension}");
    }
    let mut wrong_path = example();
    wrong_path.result.file_path = "office.pdf".into();
    assert!(EncodedEntry::parsed(wrong_path).is_err());
    let mut wrong_lane = example();
    wrong_lane.result.worker_lane = daily_parsers::contract::WorkerLane::RustCore;
    assert!(EncodedEntry::parsed(wrong_lane).is_err());
}

#[test]
fn identities_windows_and_corrupt_rows_are_misses() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let blank = negative(key("blank"), no_text());
    let item = parsed(dir, key("parse"), "Extracted text", false);
    let queries = [blank.query.clone(), item.query.clone()];
    let manifest = snapshot(vec![
        CacheReference::Parse(item.query.key.clone()),
        CacheReference::Negative(blank.query.key.clone()),
    ]);
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: vec![item],
                negatives: vec![blank],
                snapshot: Some(manifest.clone()),
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();

    let mut warm = open(dir);
    let mut different = queries.clone();
    different[0].pdf_window.as_mut().unwrap().max_pages += 1;
    different[1].key.source_guard += "-changed";
    let hits = warm.lookup(&different).unwrap();
    assert!(hits.entries.is_empty());
    different[1].key.source_guard = queries[1].key.source_guard.clone();
    different[1].key.profile_hash = "d".repeat(64);
    let hits = warm.lookup(&different).unwrap();
    assert!(hits.entries.is_empty());
    assert_eq!(lookup_snapshot(&mut warm, &manifest, &hits).unwrap(), None);
    drop(warm);

    let sql = direct(dir);
    sql.execute("UPDATE parse_cache SET content_sha256=?1", ["d".repeat(64)])
        .unwrap();
    sql.execute("UPDATE pdf_negative_cache SET payload=x'00'", [])
        .unwrap();
    drop(sql);
    let mut warm = open(dir);
    let hits = warm.lookup(&queries).unwrap();
    assert!(hits.entries.is_empty());
    assert_eq!(lookup_snapshot(&mut warm, &manifest, &hits).unwrap(), None);
}

#[test]
fn large_pdf_window_rejects_legacy_observations_with_a_valid_record_hash() {
    let mut window = window();
    window.max_pages = 10_000;
    let checked = daily_parsers::settings::pdf_sample_pages(
        window.max_pages,
        window.max_pages,
        &window.policy_version,
    );
    let mut observed = observation(&checked, false);
    observed.page_count = window.max_pages;
    let mut payload =
        serde_json::json!({"window": &window, "evidence": PdfNegative::NoText(observed)});
    let query = CacheQuery {
        key: key("historical-pdf"),
        pdf_window: Some(window.clone()),
    };
    let temp = tempfile::tempdir().unwrap();
    open(temp.path()).initialize().unwrap();
    let db = direct(temp.path());
    let hit = |payload: &serde_json::Value| {
        let bytes = serde_json::to_vec(payload).unwrap();
        let sha = super::records::entry_hash(b"negative", &query.key, &[&bytes]);
        db.execute(
            "INSERT OR REPLACE INTO pdf_negative_cache
             (file_id,source_guard,profile_hash,payload,record_sha256,last_access_day,written_at_ms)
             VALUES (?1,?2,?3,?4,?5,0,0)",
            rusqlite::params![
                query.key.file_id,
                query.key.source_guard,
                query.key.profile_hash,
                bytes,
                sha
            ],
        )
        .unwrap();
        open(temp.path())
            .lookup([&query])
            .unwrap()
            .get(&query.key)
            .is_some()
    };
    assert!(hit(&payload));
    let pages = &mut payload["evidence"]["no_text"]["pages"];
    let observations = pages
        .as_object_mut()
        .unwrap()
        .remove("observations")
        .unwrap();
    assert!(!hit(&payload));
    payload["evidence"]["no_text"]["pages"]["observations"] = serde_json::Value::Null;
    assert!(!hit(&payload));
    payload["evidence"]["no_text"]["pages"]["observations"] = serde_json::json!([]);
    assert!(!hit(&payload));
    payload["evidence"]["no_text"]["pages"]["observations"] = observations;
    payload["evidence"]["no_text"]["page_count"] = 0.into();
    assert!(!hit(&payload));
    payload["evidence"]["no_text"]["page_count"] = window.max_pages.into();
    payload["evidence"]["no_text"]["pages"]["policy_version"] = "pdf_text_presence_v1".into();
    assert!(!hit(&payload));
}

#[test]
fn pdf_negative_cache_requires_the_matching_native_parse_diagnostic() {
    let damaged = native_error("PARSER_FAILED", "FPDF_ERR_FORMAT", false);
    let protected = native_error("PDF_PROTECTED", "FPDF_ERR_PASSWORD", false);
    for (variant, valid, other) in [
        (PdfNegative::Damaged as fn(_) -> _, &damaged, &protected),
        (PdfNegative::PasswordProtected, &protected, &damaged),
    ] {
        let encode = |error| EncodedEntry::negative(negative(key("legacy-pdf"), variant(error)));
        assert!(encode(valid.clone()).is_ok());
        assert!(encode(WorkerDiagnostic {
            file_path: Some("old.pdf".into()),
            ..valid.clone()
        })
        .is_ok());
        for (field, error) in [
            ("variant", other.clone()),
            ("timeout", native_error("PARSER_TIMEOUT", "timed out", true)),
            (
                "retryable",
                WorkerDiagnostic {
                    retryable: true,
                    ..valid.clone()
                },
            ),
            (
                "stage",
                WorkerDiagnostic {
                    stage: "classify".into(),
                    ..valid.clone()
                },
            ),
            (
                "backend",
                WorkerDiagnostic {
                    backend: Some("light_text_v2".into()),
                    ..valid.clone()
                },
            ),
            (
                "missing backend",
                WorkerDiagnostic {
                    backend: None,
                    ..valid.clone()
                },
            ),
            (
                "message",
                WorkerDiagnostic {
                    message: format!("{} ", valid.message),
                    ..valid.clone()
                },
            ),
        ] {
            match encode(error) {
                Err(error) => assert_eq!(error.code, "SCAN_CACHE_INVALID", "{field}"),
                Ok(_) => panic!("accepted invalid PDF negative cache field: {field}"),
            }
        }
    }
}

#[test]
fn cached_pdf_extraction_requires_matching_text_or_complete_image_evidence() {
    use daily_parsers::contract::OCR_RANGE_LABEL;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let image = || {
        let mut item = parsed(dir, key("image"), "Page 2", true);
        item.query.pdf_window.as_mut().unwrap().selected_pages = Some(vec![2]);
        let mut observed = observation(&[1, 2], false);
        observed.page_count = 2;
        for page in observed.pages.observations.as_mut().unwrap() {
            page.has_image = Some(true);
        }
        item.pdf_observation = Some(observed);
        let audit = item.result.evidence_audit.as_mut().unwrap();
        audit.read_ranges.as_mut().unwrap()[0].label = Some(OCR_RANGE_LABEL.into());
        audit.content_units.as_mut().unwrap()[0].ranges[0].label = Some(OCR_RANGE_LABEL.into());
        item
    };
    let valid = image();
    let query = valid.query.clone();
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: vec![valid],
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    let hit = || {
        open(dir)
            .lookup([&query])
            .unwrap()
            .get(&query.key)
            .is_some()
    };
    assert!(hit());
    let mut missing = image();
    let observed = missing.pdf_observation.as_mut().unwrap();
    observed.pages.observations.as_mut().unwrap()[0].has_image = None;
    let mut native = image();
    native.query.pdf_window.as_mut().unwrap().selected_pages = None;
    let mut partial = image();
    partial.query.pdf_window.as_mut().unwrap().max_pages = 2;
    partial.pdf_observation.as_mut().unwrap().page_count = 3;
    let mut outside = image();
    outside.query.pdf_window.as_mut().unwrap().selected_pages = Some(vec![2, 3]);
    for (case, item) in [
        ("missing image evidence", missing),
        ("no text in a native result", native),
        ("incomplete document", partial),
        ("unreported selection past the last page", outside),
    ] {
        assert_eq!(
            EncodedEntry::parsed(item).err().expect(case).code,
            "SCAN_CACHE_INVALID"
        );
    }
    let db = direct(dir);
    let (payload, backend, content_hash, source_hash): (Vec<u8>, String, String, String) = db
        .query_row(
            "SELECT payload,parser_backend,content_sha256,source_sha256 FROM parse_cache",
            [],
            |row| row.try_into(),
        )
        .unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    let mut replace = |image_present| {
        record["observation"]["pages"]["observations"][0]["has_image"] =
            serde_json::json!(image_present);
        let bytes = serde_json::to_vec(&record).unwrap();
        let sha = super::records::entry_hash(
            b"parse",
            &query.key,
            &[
                &bytes,
                backend.as_bytes(),
                content_hash.as_bytes(),
                source_hash.as_bytes(),
            ],
        );
        db.execute(
            "UPDATE parse_cache SET payload=?,record_sha256=?",
            rusqlite::params![bytes, sha],
        )
        .unwrap();
    };
    replace(false);
    assert!(!hit());
    replace(true);
    assert!(hit());
    let mut hits = open(dir).lookup([&query]).unwrap();
    assert!(matches!(
        hits.take_for_scan(&query),
        Some(CacheValue::Parsed(_))
    ));
    let mut text = parsed(dir, query.key.clone(), "Page 2", true);
    text.query = query.clone();
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: vec![text],
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    let mut hits = open(dir).lookup([&query]).unwrap();
    assert!(matches!(hits.get(&query.key), Some(CacheValue::Parsed(_))));
    assert!(hits.take_for_scan(&query).is_none());
    assert!(hits.entries.is_empty());
    open(dir)
        .commit_at(
            CacheBatch {
                negatives: vec![CachedNegative {
                    query: query.clone(),
                    evidence: PdfNegative::NoText(image().pdf_observation.unwrap()),
                }],
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    let mut hits = open(dir).lookup([&query]).unwrap();
    assert!(matches!(
        hits.get(&query.key),
        Some(CacheValue::Negative(_))
    ));
    assert!(hits.take_for_scan(&query).is_none());
    assert!(hits.entries.is_empty());
}

#[test]
fn rejects_incomplete_observations_bad_ranges_and_unverified_references_atomically() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for evidence in [
        PdfNegative::NoText(observation(&[], false)),
        PdfNegative::NoText(observation(&[1, 2], false)),
        PdfNegative::NoText(observation(&[1, 5, 2], false)),
        PdfNegative::NoText(observation(&[1, 2, 5], true)),
        PdfNegative::Damaged(native_error("PARSER_TIMEOUT", "timed out", true)),
        PdfNegative::PasswordProtected(native_error("PDF_PROTECTED", "read failed", false)),
    ] {
        let error = open(dir)
            .commit_at(
                CacheBatch {
                    parsed: vec![parsed(dir, key("good"), "valid", false)],
                    negatives: vec![negative(key("bad"), evidence)],
                    ..CacheBatch::default()
                },
                TODAY,
            )
            .unwrap_err();
        assert_eq!(error.code, "SCAN_CACHE_INVALID");
        assert!(!dir.join(CACHE_FILENAME).exists());
    }
    let mut item = parsed(dir, key("pdf"), "Two", true);
    item.result
        .evidence_audit
        .as_mut()
        .unwrap()
        .read_ranges
        .as_mut()
        .unwrap()[0] = SourceRange::new(SourceRangeUnit::PdfPage, 3, 4, None);
    let mut after_text = observation(&[1, 2], true);
    after_text.pages.observations.as_mut().unwrap()[0].has_text = true;
    let mut extra_page = parsed(dir, key("past-hit"), "Two", true);
    extra_page.pdf_observation = Some(after_text);
    for invalid in [item, extra_page] {
        assert_eq!(
            open(dir)
                .commit_at(
                    CacheBatch {
                        parsed: vec![invalid],
                        ..CacheBatch::default()
                    },
                    TODAY
                )
                .unwrap_err()
                .code,
            "SCAN_CACHE_INVALID"
        );
    }
    let wrong = snapshot(vec![CacheReference::Parse(key("never-cached"))]);
    assert_eq!(
        open(dir)
            .commit_at(
                CacheBatch {
                    parsed: vec![parsed(dir, key("good"), "valid", false)],
                    snapshot: Some(wrong),
                    ..CacheBatch::default()
                },
                TODAY
            )
            .unwrap_err()
            .code,
        "SCAN_CACHE_INVALID"
    );
    assert!(!dir.join(CACHE_FILENAME).exists());
}

#[test]
fn replacement_must_match_the_new_snapshot_even_with_a_previous_hit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let item = parsed(dir, key("switched"), "Page 2", true);
    let query = item.query.clone();
    let positive = snapshot(vec![CacheReference::Parse(query.key.clone())]);
    let mut negative_snapshot = snapshot(vec![CacheReference::Negative(query.key.clone())]);
    negative_snapshot.key = "d".repeat(64);
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: vec![item],
                snapshot: Some(positive.clone()),
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    for (previous, new) in [
        (&positive, &negative_snapshot),
        (&negative_snapshot, &positive),
    ] {
        let replace_with_parse = new.key == positive.key;
        for manifest in [previous, new] {
            let mut cache = open(dir);
            let hits = cache.lookup([&query]).unwrap();
            assert_eq!(
                lookup_snapshot(&mut cache, previous, &hits).unwrap(),
                Some(1)
            );
            let mut batch = CacheBatch {
                hits,
                snapshot: Some(manifest.clone()),
                ..CacheBatch::default()
            };
            if replace_with_parse {
                batch
                    .parsed
                    .push(parsed(dir, query.key.clone(), "Page 2", true));
            } else {
                batch.negatives.push(negative(query.key.clone(), no_text()));
            }
            let result = cache.commit_at(batch, TODAY);
            if manifest.key == previous.key {
                assert_eq!(result.unwrap_err().code, "SCAN_CACHE_INVALID");
                continue;
            }
            result.unwrap();
            let mut cache = open(dir);
            let hits = cache.lookup([&query]).unwrap();
            assert_eq!(lookup_snapshot(&mut cache, previous, &hits).unwrap(), None);
            cache.cleanup().unwrap();
            assert!(cache.read_snapshot(&previous.key).unwrap().is_none());
            let hits = cache.lookup([&query]).unwrap();
            assert_eq!(lookup_snapshot(&mut cache, new, &hits).unwrap(), Some(1));
            let counts: (i64, i64) = direct(dir)
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM parse_cache), (SELECT COUNT(*) FROM pdf_negative_cache)",
                    [],
                    |row| row.try_into(),
                )
                .unwrap();
            assert_eq!(counts, if replace_with_parse { (1, 0) } else { (0, 1) });
        }
    }
}

#[test]
fn replaces_stale_reference_even_when_key_is_reused_and_cleanup_prunes_it() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let item = parsed(dir, key("p"), "first", false);
    let query = item.query.clone();
    let manifest = snapshot(vec![CacheReference::Parse(query.key.clone())]);
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: vec![item],
                snapshot: Some(manifest.clone()),
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();

    let replacement = parsed(dir, query.key.clone(), "replacement", false);
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: vec![replacement],
                ..CacheBatch::default()
            },
            TODAY + 100,
        )
        .unwrap();
    let mut cache = open(dir);
    let hits = cache.lookup(&[query]).unwrap();
    assert_eq!(parsed_value(&hits, &key("p")).result.content, "replacement");
    assert_eq!(lookup_snapshot(&mut cache, &manifest, &hits).unwrap(), None);
    cache.cleanup().unwrap();
    assert_eq!(
        direct(dir)
            .query_row("SELECT count(*) FROM scan_snapshots", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn does_not_modify_existing_incompatible_database() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let path = dir.join(CACHE_FILENAME);
    let old = Connection::open(&path).unwrap();
    old.execute_batch("PRAGMA user_version=3; CREATE TABLE preserved(value TEXT); INSERT INTO preserved VALUES ('do not change');").unwrap();
    drop(old);
    let before = fs::read(&path).unwrap();
    let error = ScanCache::open(dir, deadline()).err().unwrap();
    assert_eq!(error.code, "SCAN_CACHE_SCHEMA");
    assert_eq!(
        ScanCache::check(dir, deadline()).unwrap_err().code,
        "SCAN_CACHE_SCHEMA"
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(!dir.join(format!("{CACHE_FILENAME}-wal")).exists());

    let missing = dir.join("missing");
    ScanCache::check(&missing, deadline()).unwrap();
    assert!(!missing.exists());
}

#[test]
fn matching_version_and_application_id_do_not_bypass_schema_check() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    open(dir).initialize().unwrap();
    let sql = direct(dir);
    sql.execute("DROP INDEX parse_cache_written", []).unwrap();
    let before = fs::read(dir.join(format!("{CACHE_FILENAME}-wal"))).unwrap();
    assert_eq!(
        storage::verify_schema(&sql).unwrap_err().code,
        "SCAN_CACHE_SCHEMA"
    );
    assert_eq!(
        ScanCache::open(dir, deadline()).err().unwrap().code,
        "SCAN_CACHE_SCHEMA"
    );
    assert_eq!(
        fs::read(dir.join(format!("{CACHE_FILENAME}-wal"))).unwrap(),
        before
    );
}

#[test]
fn first_write_failure_does_not_strand_an_unusable_database() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let item = || parsed(dir, key("first"), "first record", false);
    let mut prepared = PreparedBatch::new(
        CacheBatch {
            parsed: vec![item()],
            ..CacheBatch::default()
        },
        deadline(),
    )
    .unwrap();
    prepared.entries[0]
        .parse
        .as_mut()
        .unwrap()
        .content_sha256
        .clear();
    let error = open(dir).commit_prepared(prepared, TODAY).unwrap_err();
    assert_eq!(error.code, "SCAN_CACHE_DATABASE_FAILED");
    let retry = open(dir);
    let query = item().query;
    assert!(retry.lookup([&query]).unwrap().entries.is_empty());
    retry
        .commit_at(
            CacheBatch {
                parsed: vec![item()],
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    assert_eq!(open(dir).lookup([&query]).unwrap().len(), 1);
    assert_eq!(wal_commits(dir), 1);
}

#[test]
fn first_write_never_claims_a_racing_database_or_orphan_log() {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let holder = open(dir);
        let unexpected = dir.join(format!("{CACHE_FILENAME}{suffix}"));
        fs::write(&unexpected, b"preserve concurrent file").unwrap();
        assert!(holder.initialize().is_err(), "{suffix}");
        assert_eq!(fs::read(&unexpected).unwrap(), b"preserve concurrent file");
        assert_eq!(dir.join(CACHE_FILENAME).exists(), suffix.is_empty());
        assert!(ScanCache::open(dir, deadline()).is_err(), "{suffix}");
        assert_eq!(fs::read(&unexpected).unwrap(), b"preserve concurrent file");
    }
}

#[test]
fn first_write_leaves_a_concurrent_v4_database_and_its_live_wal_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let holder = open(dir);
    let path = dir.join(CACHE_FILENAME);
    let other = direct(dir);
    other
        .execute_batch("PRAGMA auto_vacuum=FULL; PRAGMA journal_mode=WAL; BEGIN IMMEDIATE")
        .unwrap();
    other.execute_batch(storage::SCHEMA).unwrap();
    other
        .execute_batch("INSERT INTO scan_snapshots VALUES('other',x'01','[]','proof',0,0); COMMIT")
        .unwrap();
    let wal = dir.join(format!("{CACHE_FILENAME}-wal"));
    let original = (fs::read(&path).unwrap(), fs::read(&wal).unwrap());
    assert!(holder.initialize().is_err());
    assert!((fs::read(&path).unwrap(), fs::read(&wal).unwrap()) == original);
    assert_eq!(
        other
            .query_row("SELECT snapshot_key FROM scan_snapshots", [], |row| row
                .get::<_, String>(
                0
            ))
            .unwrap(),
        "other"
    );
}

#[test]
fn first_write_respects_a_too_small_limit_without_leaving_a_cache() {
    let temp = tempfile::tempdir().unwrap();
    for limit in [1024, 64 * 1024] {
        let mut holder = open(temp.path());
        holder.max_bytes = limit;
        assert!(holder.initialize().is_err());
        for suffix in ["", "-wal", "-shm", "-journal"] {
            assert!(!temp
                .path()
                .join(format!("{CACHE_FILENAME}{suffix}"))
                .exists());
        }
    }
    open(temp.path()).initialize().unwrap();
}

#[test]
fn first_write_does_not_rebuild_an_existing_zero_length_database() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(CACHE_FILENAME);
    fs::write(&path, []).unwrap();
    assert_eq!(
        ScanCache::open(temp.path(), deadline()).err().unwrap().code,
        "SCAN_CACHE_SCHEMA"
    );
    assert_eq!(fs::metadata(path).unwrap().len(), 0);
}

#[test]
fn integrity_deadline_is_checked_even_if_sqlite_returns_ok() {
    let db = Connection::open_in_memory().unwrap();
    let stop = Instant::now() + Duration::from_millis(150);
    let mut once = true;
    db.progress_handler(
        1,
        Some(move || {
            if std::mem::take(&mut once) {
                std::thread::sleep(
                    stop.saturating_duration_since(Instant::now()) + Duration::from_millis(5),
                );
            }
            false
        }),
    )
    .unwrap();
    assert_eq!(
        storage::check_integrity(&db, stop).unwrap_err().code,
        "SCAN_CACHE_DEADLINE"
    );
    let missing = tempfile::tempdir().unwrap();
    assert_eq!(
        ScanCache::check(missing.path(), stop).unwrap_err().code,
        "SCAN_CACHE_DEADLINE"
    );
}

#[test]
fn initializes_empty_schema_only_on_explicit_request() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    open(dir).commit_at(CacheBatch::default(), TODAY).unwrap();
    assert!(!dir.join(CACHE_FILENAME).exists());
    open(dir).initialize().unwrap();
    let sql = direct(dir);
    storage::verify_schema(&sql).unwrap();
    let data: (i64, i64) = sql.query_row(
        "SELECT count(*),sum(strict AND wr) FROM pragma_table_list WHERE name NOT GLOB 'sqlite_*'",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(data, (3, 3));
    assert_eq!(wal_commits(dir), 1);
}

#[test]
fn failed_eviction_rolls_back_replacements_and_cleanup_together_with_snapshot_changes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let item = parsed(dir, key("p"), "first", false);
    let query = item.query.clone();
    let manifest = snapshot(vec![CacheReference::Parse(query.key.clone())]);
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: vec![item],
                snapshot: Some(manifest.clone()),
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    let replacement = || CacheBatch {
        parsed: vec![parsed(dir, query.key.clone(), "replacement", false)],
        ..CacheBatch::default()
    };
    let assert_capacity_error = |error: ReportError| {
        assert_eq!(error.code, "SCAN_CACHE_INVALID");
        assert_eq!(error.message, "扫描缓存无法在大小上限内提交");
    };

    // 即使淘汰所有行也不可能放下 SQLite 文件，强制在事务末尾失败。
    let mut cache = open(dir);
    cache.max_bytes = 1;
    assert_capacity_error(cache.commit_at(replacement(), TOMORROW).unwrap_err());
    let mut cache = open(dir);
    let hits = cache.lookup([&query]).unwrap();
    assert_eq!(parsed_value(&hits, &query.key).result.content, "first");
    assert!(lookup_snapshot(&mut cache, &manifest, &hits)
        .unwrap()
        .is_some());

    // 正常替换使旧快照失效。清理先裁剪该快照，再次淘汰失败时两种删除都要回滚。
    cache.commit_at(replacement(), TOMORROW).unwrap();
    let mut cache = open(dir);
    assert!(cache.read_snapshot(&manifest.key).unwrap().is_some());
    let prior = cache.lookup([&query]).unwrap();
    assert_eq!(
        lookup_snapshot(&mut cache, &manifest, &prior).unwrap(),
        None
    );
    cache.max_bytes = 1;
    assert_capacity_error(cache.cleanup().unwrap_err());
    assert_eq!(
        cache.verify_hits(&prior).unwrap_err().code,
        "SCAN_CACHE_INVALID"
    );
    drop(cache);
    let cache = open(dir);
    assert!(cache.read_snapshot(&manifest.key).unwrap().is_some());
    let hits = cache.lookup([&query]).unwrap();
    assert_eq!(
        parsed_value(&hits, &query.key).result.content,
        "replacement"
    );
}

#[test]
fn a_busy_post_commit_checkpoint_does_not_undo_the_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let batch = |value: &str| CacheBatch {
        parsed: vec![parsed(dir, key("p"), &value.repeat(192 * 1024), false)],
        ..CacheBatch::default()
    };
    open(dir).commit_at(batch("a"), TODAY).unwrap();
    let reader = direct(dir);
    let busy: i64 = reader
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .unwrap();
    assert_eq!(busy, 0);
    reader.execute_batch("BEGIN").unwrap();
    let first_char = || {
        reader
            .query_row(
                "SELECT substr(content_text, 1, 1) FROM parse_cache WHERE file_id='p'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    assert_eq!(first_char(), "a");
    // 等长替换不增加活动页，提交新 WAL 后才超限。读者持有旧快照，禁止此时截断 WAL。
    let mut cache = open(dir);
    cache.max_bytes = storage::disk_len(&cache.path).unwrap() + 64 * 1024;
    let error = cache.commit_at(batch("b"), TOMORROW).unwrap_err();
    assert_eq!(error.code, "SCAN_CACHE_BUSY");
    assert_eq!(error.message, "SQLite 读事务阻止了扫描缓存检查点");
    assert_eq!(first_char(), "a");
    reader.execute_batch("COMMIT").unwrap();
    assert_eq!(first_char(), "b");
}

#[test]
fn evicts_by_access_day_under_combined_database_and_wal_budget() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let a = parsed(dir, key("older"), &"a".repeat(52_000), false);
    let b = parsed(dir, key("newer"), &"b".repeat(52_000), false);
    let q1 = a.query.clone();
    let q2 = b.query.clone();
    let manifest = snapshot(vec![CacheReference::Parse(b.query.key.clone())]);
    open(dir)
        .commit_at(
            CacheBatch {
                parsed: vec![b, a],
                snapshot: Some(manifest),
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    let warm = open(dir);
    let hits = warm.lookup(std::slice::from_ref(&q1)).unwrap();
    warm.commit_at(
        CacheBatch {
            hits,
            ..CacheBatch::default()
        },
        TOMORROW,
    )
    .unwrap();

    let mut cache = open(dir);
    cache.max_bytes = 155_000;
    cache.cleanup().unwrap();
    let hits = cache.lookup(&[q1, q2]).unwrap();
    assert_eq!(hits.entries.keys().collect::<Vec<_>>(), vec![&key("older")]);
    assert!(storage::disk_len(&cache.path).unwrap() <= cache.max_bytes);
    assert_eq!(
        direct(dir)
            .query_row("SELECT count(*) FROM scan_snapshots", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn expired_holder_and_results_from_released_lock_cannot_commit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let holder = open(dir);
    let hits = holder.lookup(&[]).unwrap();
    drop(holder);
    assert_eq!(
        open(dir)
            .commit_at(
                CacheBatch {
                    hits,
                    parsed: vec![parsed(dir, key("stale"), "stale", false)],
                    ..CacheBatch::default()
                },
                TODAY
            )
            .unwrap_err()
            .code,
        "SCAN_CACHE_INVALID"
    );

    let limit = Instant::now() + Duration::from_millis(100);
    let expired = ScanCache::open(dir, limit).unwrap();
    std::thread::sleep(limit.saturating_duration_since(Instant::now()) + Duration::from_millis(5));
    assert_eq!(
        expired
            .commit_at(
                CacheBatch {
                    parsed: vec![parsed(dir, key("expired"), "expired", false)],
                    ..CacheBatch::default()
                },
                TODAY
            )
            .unwrap_err()
            .code,
        "SCAN_CACHE_DEADLINE"
    );
    assert!(!dir.join(CACHE_FILENAME).exists());
    open(dir).initialize().unwrap();
}

#[test]
fn connection_deadline_interrupts_long_queries_and_rolls_back_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("progress.sqlite3");
    let stop = Instant::now() + Duration::from_millis(400);
    let opened = storage::open(&path, OpenFlags::default(), stop).unwrap();
    let mut moved = vec![opened].pop().unwrap();
    moved
        .execute("CREATE TABLE marker(id INTEGER)", [])
        .unwrap();
    let tx = moved.transaction().unwrap();
    tx.execute("INSERT INTO marker VALUES(1)", []).unwrap();
    let query = tx.query_row(
        "WITH RECURSIVE records(id) AS (SELECT 1 UNION ALL SELECT id+1 FROM records WHERE id<100000000)
         SELECT sum(id) FROM records", [], |row| row.get::<_, i64>(0)
    );
    assert_eq!(
        query.as_ref().unwrap_err().sqlite_error_code(),
        Some(rusqlite::ErrorCode::OperationInterrupted)
    );
    assert_eq!(
        storage::sql(stop, query).unwrap_err().code,
        "SCAN_CACHE_DEADLINE"
    );
    drop(tx);
    drop(moved);
    let reader = Connection::open(&path).unwrap();
    assert_eq!(
        reader
            .query_one("SELECT count(*) FROM marker", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn sqlite_writer_wait_uses_remaining_deadline_and_commits_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    open(dir).initialize().unwrap();
    let other = direct(dir);
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = Instant::now();
    let cache = ScanCache::open(dir, start + Duration::from_millis(180)).unwrap();
    let error = cache
        .commit_at(
            CacheBatch {
                parsed: vec![parsed(dir, key("blocked"), "pending", false)],
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap_err();
    assert!(matches!(
        error.code,
        "SCAN_CACHE_BUSY" | "SCAN_CACHE_DEADLINE"
    ));
    assert!(
        start.elapsed() >= Duration::from_millis(150) && start.elapsed() < Duration::from_secs(2)
    );
    assert_eq!(wal_commits(dir), 1);
    other.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        other
            .query_row("SELECT count(*) FROM parse_cache", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

const CHILD_ENV: &str = "AI_DAILY_SCAN_CACHE_TEST_CHILD";

#[test]
fn cache_lock_child() {
    let Some(dir) = std::env::var_os(CHILD_ENV).map(PathBuf::from) else {
        return;
    };
    let cache = open(&dir);
    if dir.join("crash-first-batch").exists() {
        assert!(cache.connection.is_none());
        let _installed =
            storage::install_empty(&cache.path, cache.max_bytes, cache.deadline).unwrap();
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(!dir.join(format!("{CACHE_FILENAME}{suffix}")).exists());
        }
        let writer = storage::open(
            &cache.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE,
            cache.deadline,
        )
        .unwrap();
        writer.execute_batch(
            "PRAGMA cache_size=4; BEGIN IMMEDIATE;
             INSERT INTO scan_snapshots VALUES('uncommitted',zeroblob(1048576),'[]','synthetic',1,1)"
        ).unwrap();
        assert!(
            fs::metadata(dir.join(format!("{CACHE_FILENAME}-wal")))
                .unwrap()
                .len()
                > 32
        );
        std::process::exit(0);
    }
    assert!(cache.connection.is_some());
    fs::write(dir.join("ready"), b"ready").unwrap();
    let timeout = deadline();
    while Instant::now() < timeout {
        if dir.join("exit-request").exists() {
            // Exit while owning the OS lock, without running Rust destructors.
            std::process::exit(0);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("parent did not release independent process");
}

fn child_command(dir: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .arg("--exact")
        .arg("scan::cache::tests::cache_lock_child")
        .env(CHILD_ENV, dir)
        .stdout(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

#[test]
fn first_write_process_exit_during_wal_spill_keeps_a_complete_empty_schema() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let old = dir.join("legacy.sqlite3");
    fs::write(&old, b"historical bytes").unwrap();
    fs::write(dir.join("crash-first-batch"), b"").unwrap();
    assert!(child_command(dir).status().unwrap().success());
    let survivor = open(dir);
    storage::verify_schema(survivor.connection.as_ref().unwrap()).unwrap();
    assert_eq!(
        direct(dir)
            .query_row("SELECT count(*) FROM scan_snapshots", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let entry = parsed(dir, key("retry"), "retry after crash", false);
    let query = entry.query.clone();
    survivor
        .commit_at(
            CacheBatch {
                parsed: vec![entry],
                ..CacheBatch::default()
            },
            TODAY,
        )
        .unwrap();
    assert_eq!(open(dir).lookup([&query]).unwrap().len(), 1);
    ScanCache::check(dir, deadline()).unwrap();
    assert_eq!(fs::read(old).unwrap(), b"historical bytes");
}

#[test]
fn independent_process_lock_counts_wait_and_recovers_without_deleting_lock_file() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    open(dir).initialize().unwrap();
    let mut child = child_command(dir).spawn().unwrap();
    let timeout = deadline();
    while !dir.join("ready").exists() && Instant::now() < timeout {
        assert!(child.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(dir.join("ready").exists());
    let start = Instant::now();
    let error = ScanCache::open(dir, start + Duration::from_millis(150))
        .err()
        .unwrap();
    assert_eq!(error.code, "REPORT_ALREADY_RUNNING");
    assert!(
        start.elapsed() >= Duration::from_millis(120) && start.elapsed() < Duration::from_secs(2)
    );
    fs::write(dir.join("exit-request"), b"exit").unwrap();
    assert!(child.wait().unwrap().success());
    assert!(fs::read_dir(dir).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".lock")));
    let cache = open(dir);
    assert!(cache.connection.is_some());
}
