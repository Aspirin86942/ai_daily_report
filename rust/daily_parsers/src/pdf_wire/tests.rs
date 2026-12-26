use super::*;

#[test]
fn explicit_text_pages_do_not_select_ocr_or_increase_the_frame_budget() {
    let PdfCommand::InspectAndExtract(mut request) = business_request(200, true) else {
        unreachable!()
    };
    let text_limit = business_request(200, true).response_frame_limit();
    let inspection_limit = business_request(200, false).response_frame_limit();
    for ocr in [false, true] {
        let pages = vec![3, 1];
        request.parse.parser_limits = if ocr {
            ParserLimits::PdfImageOcr {
                max_pages: 2,
                excerpt_max_chars: 200,
                selected_pages: pages.clone(),
            }
        } else {
            ParserLimits::Pdf {
                max_pages: 2,
                excerpt_max_chars: 200,
                selected_pages: Some(pages.clone()),
            }
        };
        for extract in [false, true] {
            request.extract = extract;
            request.validate().unwrap();
            assert_eq!(request.excerpt_max_chars(), 200);
            assert_eq!(request.ocr_pages(), ocr.then_some(pages.as_slice()));
            assert_eq!(request.extraction_pages(3, Some(2)), pages);
            assert_eq!(
                request.can_extract(ClassifyStatus::TextInParseWindow),
                extract && !ocr
            );
            assert_eq!(
                request.can_extract(ClassifyStatus::NoTextInParseWindow),
                extract && ocr
            );
            assert!(!request.can_extract(ClassifyStatus::Error));
            let command = PdfCommand::InspectAndExtract(request.clone());
            assert_eq!(
                command.response_frame_limit(),
                if extract {
                    text_limit
                } else {
                    inspection_limit
                }
            );
        }
    }
    assert_eq!(text_limit - inspection_limit, MAX_AUDIT_BYTES + 6 * 200);
}

#[test]
fn selected_pages_must_exist_even_when_they_emit_no_ranges() {
    let audit = ParsedContentAudit::default();
    assert!(validate_extraction_ranges(&audit, &[2], 2, None).is_ok());
    for pages in [[2, 3], [0, 2]] {
        assert!(validate_extraction_ranges(&audit, &pages, 2, None).is_err());
    }
}

#[test]
fn frames_use_a_fixed_little_endian_length_and_handle_large_values() {
    use crate::contract::{AuditTextBuilder, ContentUnitKind, SourceRange};

    let command = business_request(400_000, true);
    let limit = command.response_frame_limit();
    let PdfCommand::InspectAndExtract(request) = command else {
        unreachable!()
    };
    let mut builder = AuditTextBuilder::new(400_000, "pdf");
    let range = SourceRange::new(SourceRangeUnit::PdfPage, 1, 2, None);
    builder.read(range.clone());
    assert!(builder.push(&"中".repeat(400_000), ContentUnitKind::Text, vec![range]));
    let (content, evidence_audit, truncated) = builder.finish();
    let response = PdfResponse {
        classification: ClassifyResult {
            page_audit: Some(crate::contract::PdfPageAudit {
                policy_version: request.policy_version.clone(),
                checked_pages: vec![1],
                observations: Some(vec![crate::contract::PdfPageObservation {
                    page: 1,
                    has_text: true,
                    has_image: Some(false),
                }]),
            }),
            status: ClassifyStatus::TextInParseWindow,
            page_count: Some(1),
            result_examined_pages: Some(1),
            diagnostic: None,
        },
        extraction: Some(Ok(ParseResult {
            file_path: request.parse.file_path.clone(),
            file_type: request.parse.file_type.clone(),
            content,
            evidence_audit: Some(evidence_audit),
            parser_backend: request.parse.backend,
            worker_lane: request.parse.backend.lane(),
            truncated,
            duration_ms: 0,
            observed_source_version: request.parse.expected_source_version.clone(),
        })),
        native_document_opens: 1,
        native_page_reads: 1,
    };
    response.validate_for(&request).unwrap();
    let payload = PdfResponseFrame {
        version: PDF_PROTOCOL_VERSION,
        id: 1,
        reply: PdfReply::InspectAndExtract(Box::new(response.clone())),
    };
    let mut frame = Vec::new();
    write_frame(&mut frame, &payload, limit).unwrap();
    assert_eq!(
        u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize,
        frame.len() - 4
    );
    assert!(frame.len() > 1024 * 1024);
    let mut reader = frame.as_slice();
    let decoded: PdfResponseFrame = read_frame(&mut reader, limit).unwrap().unwrap();
    let PdfReply::InspectAndExtract(decoded_response) = decoded.reply else {
        unreachable!()
    };
    assert_eq!(*decoded_response, response);
    assert!(read_frame::<PdfResponseFrame>(&mut reader, limit)
        .unwrap()
        .is_none());
}

#[test]
fn partial_or_oversize_frames_cannot_be_mistaken_for_eof() {
    for mut truncated in [&[1_u8, 0][..], b"\x04\0\0\0{\""] {
        assert_eq!(
            read_frame::<String>(&mut truncated, MAX_RESPONSE_FRAME)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
    let size = (MAX_REQUEST_FRAME as u32 + 1).to_le_bytes();
    assert_eq!(
        read_frame::<String>(&mut size.as_slice(), MAX_REQUEST_FRAME)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn default_response_rejects_oversize_header_before_reading_any_body() {
    struct NoBody;
    impl Read for NoBody {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("an oversized frame must be rejected at the header");
        }
    }

    let limit = business_request(60_000, true).response_frame_limit();
    assert!((MAX_AUDIT_BYTES..MAX_AUDIT_BYTES + 1024 * 1024).contains(&limit));
    assert!(business_request(60_000, false).response_frame_limit() < 16 * 1024);
    assert_eq!(PdfCommand::Hello.response_frame_limit(), HELLO_FRAME_LIMIT);
    let header = (limit as u32 + 1).to_le_bytes();
    let mut input = header.as_slice().chain(NoBody);
    let error = read_frame::<PdfResponseFrame>(&mut input, limit).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);

    let maximum = business_request(10_000_000, true).response_frame_limit();
    assert!(maximum >= 60_000_000 + MAX_AUDIT_BYTES);
    assert!(maximum <= MAX_RESPONSE_FRAME);
}

#[test]
fn pdf_negative_diagnostics_preserve_wire_acceptance() {
    use ClassifyStatus::{Error, Unknown};

    let PdfCommand::InspectAndExtract(request) = business_request(200, true) else {
        unreachable!()
    };
    let backend = ParserBackend::RustPdfiumV3.as_str();
    for (code, message, kind) in [
        (
            "PARSER_FAILED",
            "FPDF_ERR_FORMAT",
            Some(PdfNegativeKind::InvalidPdf),
        ),
        (
            "PDF_PROTECTED",
            "FPDF_ERR_PASSWORD",
            Some(PdfNegativeKind::Protected),
        ),
        ("PARSER_FAILED", "FPDF_ERR_FORMAT ", None),
        ("PDF_PROTECTED", "FPDF_ERR_FORMAT", None),
        ("PARSER_TIMEOUT", "timed out", None),
        ("PARSER_TIMEOUT", "FPDF_ERR_FORMAT", None),
    ] {
        for (status, retryable, stage, reported_backend, accepted) in [
            (Error, false, "parse", Some(backend), true),
            (Error, false, "classify", Some(backend), true),
            (Error, false, "", Some(backend), true),
            (Error, true, "parse", Some(backend), false),
            (Unknown, true, "classify", Some(backend), true),
            (Unknown, false, "classify", Some(backend), false),
            (Error, false, "parse", Some("light_text_v2"), false),
            (Error, false, "parse", None, false),
        ] {
            let mut response = PdfResponse {
                classification: ClassifyResult {
                    status,
                    page_count: None,
                    result_examined_pages: None,
                    page_audit: None,
                    diagnostic: Some(WorkerDiagnostic {
                        error_code: code.into(),
                        message: message.into(),
                        retryable,
                        stage: stage.into(),
                        file_path: Some(request.parse.file_path.clone()),
                        backend: reported_backend.map(str::to_owned),
                    }),
                },
                extraction: None,
                native_document_opens: 1,
                native_page_reads: 0,
            };
            assert_eq!(
                response.validate_for(&request).is_ok(),
                accepted,
                "{response:?}"
            );
            if accepted {
                let expected = if status == Error { kind } else { None };
                assert_eq!(response.negative_kind(), expected, "{response:?}");

                response.native_document_opens = 0;
                response.validate_for(&request).unwrap();
                assert_eq!(response.negative_kind(), None);

                response.native_document_opens = 1;
                response.classification.page_count = Some(1);
                response.validate_for(&request).unwrap();
                assert_eq!(response.negative_kind(), None);

                response
                    .classification
                    .diagnostic
                    .as_mut()
                    .unwrap()
                    .file_path = None;
                assert!(response.validate_for(&request).is_err());
            }
        }
    }
}

#[test]
fn pdf_negative_no_text_requires_a_complete_window_without_extraction() {
    use crate::contract::{PdfPageAudit, PdfPageObservation};

    let PdfCommand::InspectAndExtract(mut request) = business_request(200, true) else {
        unreachable!()
    };
    let mut response = PdfResponse {
        classification: ClassifyResult {
            status: ClassifyStatus::NoTextInParseWindow,
            page_count: Some(1),
            result_examined_pages: Some(1),
            page_audit: Some(PdfPageAudit {
                policy_version: request.policy_version.clone(),
                checked_pages: vec![1],
                observations: Some(vec![PdfPageObservation {
                    page: 1,
                    has_text: false,
                    has_image: Some(true),
                }]),
            }),
            diagnostic: None,
        },
        extraction: None,
        native_document_opens: 1,
        native_page_reads: 1,
    };
    response.validate_for(&request).unwrap();
    assert_eq!(response.negative_kind(), Some(PdfNegativeKind::NoText));
    response.classification.page_count = Some(2);
    assert!(response.validate_for(&request).is_err());
    response.classification.page_count = Some(1);

    request.parse.parser_limits = ParserLimits::PdfImageOcr {
        max_pages: 1,
        excerpt_max_chars: 200,
        selected_pages: vec![1],
    };
    response.extraction = Some(Err(WorkerDiagnostic {
        error_code: "PARSER_TIMEOUT".into(),
        message: "timed out".into(),
        retryable: true,
        stage: "parse".into(),
        file_path: Some(request.parse.file_path.clone()),
        backend: Some(ParserBackend::RustPdfiumV3.as_str().into()),
    }));
    response.validate_for(&request).unwrap();
    assert_eq!(response.negative_kind(), None);
}

#[test]
fn interrupted_inspections_allow_only_the_observed_prefix_before_a_text_hit() {
    use crate::contract::{PdfPageAudit, PdfPageObservation};

    let PdfCommand::InspectAndExtract(mut request) = business_request(200, false) else {
        unreachable!()
    };
    request.inspect_max_pages = 3;
    let wrong_order = "PDF page observations do not match the request";
    let wrong_status = "PDF classification does not match its observations";
    for (observed, expected) in [
        (&[][..], Ok(())),
        (&[(1, false), (2, false)], Ok(())),
        (&[(1, false), (5, false)], Err(wrong_order)),
        (&[(1, true), (2, false)], Err(wrong_order)),
        (&[(1, true), (2, true)], Err(wrong_order)),
        (&[(1, false), (2, true)], Err(wrong_status)),
    ] {
        let count = observed.len() as u64;
        let response = PdfResponse {
            classification: ClassifyResult {
                status: ClassifyStatus::Unknown,
                page_count: Some(5),
                result_examined_pages: Some(count),
                page_audit: Some(PdfPageAudit {
                    policy_version: request.policy_version.clone(),
                    checked_pages: observed.iter().map(|&(page, _)| page).collect(),
                    observations: Some(
                        observed
                            .iter()
                            .map(|&(page, has_text)| PdfPageObservation {
                                page,
                                has_text,
                                has_image: None,
                            })
                            .collect(),
                    ),
                }),
                diagnostic: Some(WorkerDiagnostic {
                    error_code: "PARSER_TIMEOUT".into(),
                    message: "timed out".into(),
                    retryable: true,
                    stage: "classify".into(),
                    file_path: Some(request.parse.file_path.clone()),
                    backend: Some(request.parse.backend.as_str().into()),
                }),
            },
            extraction: None,
            native_document_opens: 1,
            native_page_reads: count,
        };
        assert_eq!(
            response.validate_for(&request),
            expected.map_err(str::to_owned),
            "{observed:?}"
        );
    }
}

fn business_request(chars: u64, extract: bool) -> PdfCommand {
    PdfCommand::InspectAndExtract(Box::new(InspectAndExtract::new(
        ParseRequest {
            file_path: r"C:\synthetic\test.pdf".into(),
            file_type: ".pdf".into(),
            backend: ParserBackend::RustPdfiumV3,
            remaining_timeout_ms: 500,
            max_file_size_bytes: 1024 * 1024,
            parser_limits: ParserLimits::Pdf {
                max_pages: 20,
                excerpt_max_chars: chars,
                selected_pages: None,
            },
            expected_source_version: "mtime_ns=1:size=1".into(),
        },
        20,
        "pdf_text_presence_v2".into(),
        extract,
    )))
}
