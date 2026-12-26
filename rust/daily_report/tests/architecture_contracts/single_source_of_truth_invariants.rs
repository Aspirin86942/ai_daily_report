//! 各业务领域独立报告归属偏移。共享同一次生产源码解析，保留原测试名作为过滤前缀。

use super::{has_phase_set, production_sources, source::ProductionTokens, writes_indexed_reports};

const REPORT: &str = "daily_report/src/";

fn production_owners(
    label: &str,
    scope: &str,
    matches: impl Fn(&ProductionTokens) -> bool,
) -> Vec<&'static str> {
    let owners: Vec<_> = production_sources()
        .iter()
        .filter_map(|(path, file)| {
            let relative = path.strip_prefix(scope)?;
            matches(&file.tokens).then_some(relative)
        })
        .collect();
    // 与依赖图分开导出。只列出当前生产代码中实际命中的文件。
    let files: Vec<_> = owners.iter().map(|path| format!("{scope}{path}")).collect();
    println!(
        "owner {}",
        serde_json::json!({"rule": label, "files": files})
    );
    owners
}

#[track_caller]
fn assert_owners(
    label: &str,
    scope: &str,
    allowed: &[&str],
    matches: impl Fn(&ProductionTokens) -> bool,
) {
    let owners = production_owners(label, scope, matches);
    assert!(!owners.is_empty(), "missing production owner for {label}");
    for owner in owners {
        assert!(
            allowed.iter().any(|path| path
                .strip_suffix('*')
                .map_or(*path == owner, |prefix| owner.starts_with(prefix))),
            "{label} in {scope}{owner}; expected an owner in {allowed:?}"
        );
    }
}

#[test]
fn snapshot_references_and_kinds() {
    // SQL 字符串、测试固件和仅使用单列的过期检查不构成快照引用。
    assert_owners("run snapshot column pair", REPORT, &["store/*"], |tokens| {
        tokens.field_accesses.contains("snapshot_path")
            && tokens.field_accesses.contains("snapshot_sha256")
    });
    for kind in [
        "personal-input",
        "personal-materials",
        "model-plan",
        "model-request",
        "model-response",
    ] {
        let prefix = format!("{kind}-");
        assert_owners(kind, REPORT, &["snapshots.rs"], |tokens| {
            tokens.strings.contains(kind) || tokens.strings.contains(&prefix)
        });
    }
}

#[test]
fn template_engine_stays_in_reports() {
    assert_owners("MiniJinja", "", &["daily_report/src/reports/*"], |tokens| {
        tokens.direct_dependencies.contains("minijinja")
    });
}

#[test]
fn external_services_and_file_formats() {
    const OFFICE: &[&str] = &["daily_parsers/src/office/*"];
    for (package, allowed) in [
        ("reqwest", &["daily_report/src/model/transport.rs"][..]),
        ("url", &["daily_report/src/config/*"][..]),
        ("serde-saphyr", &["daily_report/src/config/*"][..]),
        (
            "rayon",
            &["daily_report/src/scan/*", "daily_parsers/src/discovery/*"][..],
        ),
        ("calamine", OFFICE),
        ("office_oxide", OFFICE),
        ("quick-xml", OFFICE),
        ("zip", OFFICE),
        ("encoding_rs", &["daily_parsers/src/text/*"][..]),
        ("pdfium-render", &["pdf_worker/src/*"][..]),
        ("rusto-core", &["pdf_worker/src/ocr/*"][..]),
    ] {
        assert_owners(package, "", allowed, |tokens| {
            tokens.direct_dependencies.contains(package)
        });
    }
}

#[test]
fn attachment_labels_and_links() {
    // 扫描构造材料元数据，读取集中在来源类型。单独的请求 context 或运行 context 不是材料字段。
    assert_owners(
        "personal context in source metadata",
        REPORT,
        &["reports/data.rs", "run/personal_scan.rs"],
        |tokens| {
            tokens.field_accesses.contains("coverage_limits")
                && tokens.strings.contains("personal")
                && tokens.strings.contains("context")
        },
    );
    // 历史模板保留原样。Rust 发布及检索必须共用解析标题、链接和截断说明的词表。
    for label in [
        "本次读取",
        "变更前",
        "变更后",
        "表头、标题或单位",
        "用户陈述",
    ] {
        assert_owners(label, REPORT, &["reports/personal/material.rs"], |tokens| {
            tokens.strings.contains(label)
        });
    }
    for prefix in ["[查看相同原文](#", "附件因字节上限省略了", "省略补充材料 "]
    {
        assert_owners(
            prefix,
            REPORT,
            &["reports/personal/material.rs"],
            |tokens| {
                tokens
                    .strings
                    .iter()
                    .any(|literal| literal.contains(prefix))
            },
        );
    }
}

#[test]
fn source_identity_and_discovery() {
    assert_owners("usable excerpt label", REPORT, &["types.rs"], |tokens| {
        tokens.strings.contains("usable_excerpt")
    });
    assert_owners(
        "file version syntax",
        "",
        &["daily_parsers/src/discovery/mod.rs"],
        |tokens| {
            tokens
                .strings
                .iter()
                .any(|value| value.contains("mtime_ns=") || value.contains(":size="))
        },
    );
    // 类型名称也用于事项类别和普通文件描述。只对用户来源的保留编号限制所有者。
    assert_owners("user source ID", REPORT, &["reports/data.rs"], |tokens| {
        tokens.strings.contains("user_input")
    });
    assert_owners("file source ID prefix", REPORT, &["types.rs"], |tokens| {
        tokens
            .strings
            .iter()
            .any(|value| value == "src_" || value.starts_with("src_{"))
    });
    assert_owners(
        "verbatim UNC prefix",
        "",
        &["daily_parsers/src/discovery/filter.rs"],
        |tokens| {
            tokens
                .strings
                .iter()
                .any(|literal| literal.contains(r"\\?\UNC\"))
        },
    );
}

#[test]
fn scan_reasons_and_report_omissions() {
    // 扫描的额度与 OCR 原因会写入快照和来源审计，日报解释应复用扫描契约。
    for label in [
        "semantic_file_quota_exhausted",
        "pdf_classification_page_quota_exhausted",
        "pdf_text_extraction_quota_exhausted",
        "pdf_image_ocr_file_quota_exhausted",
        "pdf_image_ocr_page_quota_exhausted",
        "pdf_image_ocr_timeout",
        "pdf_image_ocr_failed",
        "pdf_protected",
    ] {
        assert_owners(label, REPORT, &["scan/mod.rs"], |tokens| {
            tokens.strings.contains(label)
        });
    }
    // 扫描原因和省略分类恰有两个同名值，各自保留自己的持久化契约。
    for label in ["file_size_policy", "office_content_missing"] {
        assert_eq!(
            production_owners(label, REPORT, |tokens| tokens.strings.contains(label)),
            ["reports/personal/types.rs", "scan/mod.rs"],
            "independent scanner and selection contracts for {label}"
        );
    }
    for label in [
        "budget",
        "read_failed",
        "ocr_budget",
        "comparison_unavailable",
        "no_usable_text",
        "out_of_scope",
    ] {
        assert_owners(label, REPORT, &["reports/personal/types.rs"], |tokens| {
            tokens.strings.contains(label)
        });
    }
}

#[test]
fn parser_limits_and_policies() {
    assert_owners(
        "PDFium companion filename",
        "",
        &["daily_parsers/src/pdf_wire.rs"],
        |tokens| tokens.strings.contains("pdfium.dll"),
    );
    let totals = ["合计", "小计", "总计", "总额"].map(String::from).into();
    assert_owners(
        "Chinese table total labels",
        "daily_parsers/src/",
        &["contract/mod.rs"],
        |tokens| tokens.label_sets.contains(&totals),
    );
    for variant in ["ParserLimits::Pdf", "ParserLimits::PdfImageOcr"] {
        assert_owners(
            variant,
            "",
            &[
                "daily_parsers/src/contract/mod.rs",
                "daily_parsers/src/pdf_wire.rs",
                "daily_report/src/scan/parse.rs",
            ],
            |tokens| tokens.uses_member(variant, &["daily_parsers::contract", "crate::contract"]),
        );
    }
    for policy in [
        "local_only",
        "on_demand",
        "pdf_text_presence_v1",
        "pdf_text_presence_v2",
    ] {
        assert_owners(policy, "", &["daily_parsers/src/settings/*"], |tokens| {
            tokens.strings.contains(policy)
        });
    }
}

#[test]
fn search_index_writes_and_revisions() {
    assert_owners(
        "indexed report writes",
        REPORT,
        &["search/storage.rs"],
        |tokens| tokens.strings.iter().any(|sql| writes_indexed_reports(sql)),
    );
    for marker in [
        "index_meta",
        "checked_revision",
        "source_revision",
        "context_ranges_revision",
    ] {
        assert_owners(
            marker,
            "daily_report/src/search",
            &["/storage.rs"],
            |tokens| tokens.strings.iter().any(|s| s.contains(marker)),
        );
    }
}

#[test]
fn model_route_and_response() {
    for field in ["finish_reason", "insufficient_quota"] {
        assert_owners(
            field,
            "daily_report/src/model/",
            &["response.rs"],
            |tokens| tokens.strings.contains(field),
        );
    }
    assert_owners(
        "personal summary prompt version",
        "daily_report/src/model/",
        &["personal/step.rs"],
        |tokens| tokens.strings.contains("summary_prompt_version"),
    );
    for marker in ["127.0.0.1:3425", "codex/", "bochu/deepseek"] {
        assert_owners(marker, REPORT, &["config/*"], |tokens| {
            tokens
                .strings
                .iter()
                .any(|literal| literal.contains(marker))
        });
    }
}

#[test]
fn retry_codes_and_error_fields() {
    for marker in [
        "REPORT_ALREADY_RUNNING",
        "IO_FAILED",
        "PROCESSING_READ_FAILED",
        "MAGPIE_UNAVAILABLE",
        "MODEL_CONNECTION_FAILED",
        "MODEL_CONNECT_TIMEOUT",
        "MODEL_RESPONSE_INTERRUPTED",
        "MODEL_TIMEOUT",
        "MODEL_RESPONSE_INVALID",
        "模型响应结构、内容范围或引用无效",
    ] {
        assert_owners(marker, REPORT, &["lib.rs"], |tokens| {
            tokens.strings.contains(marker)
        });
    }
    assert_owners(
        "CLI and scheduled error fields",
        REPORT,
        &["lib.rs"],
        |tokens| {
            tokens
                .object_keys
                .iter()
                .any(|keys| keys.contains("retryable") && keys.contains("error_code"))
        },
    );
}

#[test]
fn run_phases_and_call_metadata() {
    assert_owners(
        "report store transaction commit",
        "daily_report/src/store/",
        &["core.rs"],
        |tokens| {
            tokens.direct_methods.contains("commit")
                || tokens.uses_member("Transaction::commit", &["rusqlite"])
        },
    );
    assert_owners(
        "metadata value upsert",
        REPORT,
        &["store/core.rs"],
        |tokens| {
            tokens
                .strings
                .iter()
                .any(|sql| super::sql::upserts_metadata_values(sql))
        },
    );
    assert_owners(
        "stored period body",
        REPORT,
        &["store/periods.rs"],
        |tokens| tokens.strings.contains("周月报正文缺失"),
    );
    for phases in [
        &["'generating'", "'prepared'"][..],
        &["'db_committed'", "'generating'", "'prepared'"][..],
    ] {
        assert_owners(&phases.join(","), REPORT, &["store/queries.rs"], |tokens| {
            tokens.strings.iter().any(|sql| has_phase_set(sql, phases))
        });
    }
    for marker in ["coverage_publish:%", "model_check_success_v1:"] {
        assert_owners(marker, REPORT, &["store/queries.rs"], |tokens| {
            tokens.strings.iter().any(|s| s.contains(marker))
        });
    }
    assert_owners(
        "interrupted call transition",
        REPORT,
        &["store/calls.rs"],
        |tokens| {
            tokens.strings.iter().any(|literal| {
                literal == "CALL_RESULT_UNKNOWN" || literal.contains("'CALL_RESULT_UNKNOWN'")
            })
        },
    );
    for marker in [
        "personal_run:",
        "personal_calls:",
        "personal_summary:",
        "personal_compacted:",
    ] {
        assert_owners(marker, "", &["daily_report/src/store/*"], |tokens| {
            tokens
                .strings
                .iter()
                .any(|literal| literal.contains(marker))
        });
    }
}

#[test]
fn configuration_and_time() {
    for marker in ["personal_work", "Asia/Shanghai"] {
        let quoted = format!("'{marker}'");
        assert_owners(marker, REPORT, &["types.rs"], |tokens| {
            tokens.strings.contains(marker) || tokens.strings.iter().any(|s| s.contains(&quoted))
        });
    }
    assert_owners("FixedOffset::east_opt", REPORT, &["types.rs"], |tokens| {
        tokens.uses_member("FixedOffset::east_opt", &["chrono"])
    });
    assert_owners("personal report profile", REPORT, &["config/*"], |tokens| {
        tokens.uses_member(
            "ReportProfile::Personal",
            &["crate::config", "ai_daily_report::config"],
        )
    });
}

#[test]
fn database_files_and_opening() {
    for filename in [
        "reports.sqlite3",
        "report_search.sqlite3",
        "scan_cache_v4.sqlite3",
    ] {
        assert_owners(filename, REPORT, &["types.rs"], |tokens| {
            tokens.strings.contains(filename)
        });
    }
    for (marker, owner) in [
        ("HEALTH_DB_MISSING", "infra/sqlite.rs"),
        ("DATABASE_MISSING", "store/queries.rs"),
        ("DATABASE_PATH_REDIRECTED", "store/queries.rs"),
    ] {
        assert_owners(marker, REPORT, &[owner], |tokens| {
            tokens.strings.contains(marker)
        });
    }
    for (call, owners) in [
        (
            "Connection::open",
            &["store/core.rs", "infra/sqlite.rs"][..],
        ),
        (
            "Connection::open_with_flags",
            &["infra/sqlite.rs", "scan/cache/storage.rs"][..],
        ),
    ] {
        assert_owners(call, REPORT, owners, |tokens| {
            tokens.uses_member(call, &["rusqlite"])
        });
    }
}

#[test]
fn cache_ledger_and_report_lock() {
    for name in [".cache-ledger.json", ".cache-ledger.next"] {
        assert_owners(
            name,
            "",
            &["daily_report/src/processing_cache.rs"],
            |tokens| tokens.strings.iter().any(|literal| literal.contains(name)),
        );
    }
    let locking = &["daily_report/src/infra/locking.rs"];
    assert_owners(".report-", "", locking, |tokens| {
        tokens
            .strings
            .iter()
            .any(|literal| literal.contains(".report-"))
    });
    assert_owners(".lock", "", locking, |tokens| {
        tokens.strings.contains(".lock")
    });
}
