#[path = "support/command.rs"]
mod command;
#[cfg(any(windows, unix))]
#[path = "../../test_support/redirect.rs"]
pub mod redirect;

use ai_daily_report::{
    cli::Format,
    cli::{Cli, Command, SearchArgs, SearchKind},
    config::AppConfig,
    search,
    store::Store,
    ReportError,
};
use clap::{CommandFactory, Parser};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, process, sync::Arc, time::Instant};

fn configuration() -> (tempfile::TempDir, AppConfig) {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("config")).unwrap();
    fs::write(
        directory.path().join("config/settings.yaml"),
        format!(
            "paths:\n  work_dir: work\n  db_dir: {}\n",
            serde_json::to_string(&directory.path().join("db")).unwrap()
        ),
    )
    .unwrap();
    let config = AppConfig::load_with_env(directory.path(), None, &BTreeMap::new()).unwrap();
    (directory, config)
}

struct Fixture {
    directory: tempfile::TempDir,
    config: AppConfig,
}

impl Fixture {
    fn new() -> Self {
        let (directory, config) = configuration();
        fs::create_dir_all(&config.paths.db_dir).unwrap();
        let fixture = Self { directory, config };
        fixture
            .database()
            .execute_batch(
                "CREATE TABLE daily_reports(date TEXT PRIMARY KEY,raw_json TEXT,updated_at TEXT);
                 CREATE TABLE weekly_reports(week_label TEXT PRIMARY KEY,raw_json TEXT,updated_at TEXT);
                 CREATE TABLE monthly_reports(year_month TEXT PRIMARY KEY,raw_json TEXT,updated_at TEXT);",
            )
            .unwrap();
        fixture
    }

    fn sample() -> Self {
        let fixture = Self::new();
        fixture.put(
            "daily",
            "2026-10-15",
            json!({
                "schema_version": 2,
                "sources": [{"source_id": "old", "relative_path": "历史记录.md"}],
                "summary_items": [{"text": "历史审批记录归档", "source_ids": ["old"]}],
                "verification_items": ["核实预算"]
            }),
        );
        fixture.put(
            "daily",
            "2026-10-16",
            json!({
                "schema_version": 3,
                "sources": [
                    {"source_id": "design", "relative_path": "设计/流程方案.docx"},
                    {"source_id": "notes", "relative_path": "记录/讨论.md"}
                ],
                "content": {
                    "schema_version": 3,
                    "overview": [{"text": "事项已整理", "source_ids": ["design"]}],
                    "matters": [
                        {
                            "title": "采购审批方案",
                            "background": {"text": "已汇总流程现状", "source_ids": ["design"]},
                            "details": [
                                {"text": "集中呈现授权条件", "source_ids": ["design"]},
                                {"text": "确认执行责任", "source_ids": ["design"]}
                            ],
                            "status": {"text": "等待审批确认", "source_ids": ["design"]}
                        },
                        {
                            "title": "供应商资料核对",
                            "details": [{"text": "审批资料仍待补充", "source_ids": ["notes"]}]
                        }
                    ],
                    "pending": [{"text": "审批权限待负责人确认", "source_ids": ["notes"]}]
                }
            }),
        );
        fixture.put(
            "daily",
            "2026-10-17",
            json!({
                "schema_version": 4,
                "sources": [{"source_id": "archive", "relative_path": "归档/进展.md"}],
                "content": {
                    "overview": [{"text": "流程审批进展完成", "source_ids": ["archive"]}],
                    "matters": [], "pending": []
                }
            }),
        );
        fixture.put(
            "weekly",
            "2026-W42",
            json!({"completed_work": "本周审批流程梳理"}),
        );
        fixture.put(
            "monthly",
            "2026-10",
            json!({"overview": "本月审批情况概览"}),
        );
        fixture
    }

    fn managed() -> Self {
        let (directory, config) = configuration();
        fs::create_dir_all(&config.paths.db_dir).unwrap();
        Store::open(
            &config.paths.db_dir.join("reports.sqlite3"),
            chrono::Utc::now(),
        )
        .unwrap();
        Self { directory, config }
    }

    fn managed_daily(db: &Connection, key: &str, text: &str) {
        db.execute(
            "INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,updated_at)
             VALUES (?1,'','','',?2,'fixed') ON CONFLICT(date) DO UPDATE SET raw_json=excluded.raw_json",
            params![key, json!({"work_summary":text}).to_string()],
        ).unwrap();
    }

    fn managed_revision(db: &Connection) -> String {
        db.query_one(
            "SELECT d.value||':'||r.value||':'||schema_version
             FROM report_metadata d, report_metadata r, pragma_schema_version
             WHERE d.key='search_database_id_v1' AND r.key='search_revision_v1'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn database(&self) -> Connection {
        Connection::open(self.config.paths.db_dir.join("reports.sqlite3")).unwrap()
    }

    fn index(&self) -> Connection {
        Connection::open(self.config.paths.db_dir.join("report_search.sqlite3")).unwrap()
    }

    fn put(&self, kind: &str, key: &str, report: Value) {
        self.put_raw(kind, key, &report.to_string(), "2026-10-17T10:00:00Z");
    }

    fn put_raw(&self, kind: &str, key: &str, raw: &str, updated_at: &str) {
        let (table, column) = match kind {
            "daily" => ("daily_reports", "date"),
            "weekly" => ("weekly_reports", "week_label"),
            "monthly" => ("monthly_reports", "year_month"),
            _ => panic!("unexpected fixture kind"),
        };
        self.database()
            .execute(
                &format!(
                    "INSERT INTO {table}({column},raw_json,updated_at) VALUES (?1,?2,?3)
                     ON CONFLICT({column}) DO UPDATE SET raw_json=excluded.raw_json,updated_at=excluded.updated_at"
                ),
                params![key, raw, updated_at],
            )
            .unwrap();
    }

    fn execute(&self, args: &SearchArgs) -> Value {
        search::execute(&self.config, args).unwrap()
    }

    fn meta(&self) -> BTreeMap<String, String> {
        self.index()
            .prepare("SELECT key,value FROM index_meta")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn cli(&self, arguments: &[&str]) -> process::Output {
        command::isolated(env!("CARGO_BIN_EXE_ai-daily-report"), self.directory.path())
            .current_dir(self.directory.path())
            .arg("--config-dir")
            .arg(self.directory.path().join("config"))
            .arg("search")
            .args(arguments)
            .output()
            .unwrap()
    }

    fn cli_query(&self, query: &str) -> Value {
        let output = self.cli(&["--query", query, "--format", "json"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

fn arguments(query: &str) -> SearchArgs {
    SearchArgs {
        query: Some(query.into()),
        phrase: false,
        from: None,
        to: None,
        kind: SearchKind::All,
        source: None,
        limit: 20,
        format: Format::Text,
        reindex: false,
    }
}

fn reindex() -> SearchArgs {
    SearchArgs {
        query: None,
        reindex: true,
        ..arguments("")
    }
}

#[test]
fn chinese_fts_and_short_like_find_specific_matters() {
    let fixture = Fixture::sample();
    let result = fixture.execute(&arguments(" 采购审批 "));
    assert_eq!(result["query"], "采购审批");
    assert_eq!(result["total"], 1);
    assert_eq!(result["index_rebuilt"], true);
    let hit = &result["results"][0];
    assert_eq!(hit["title"], "采购审批方案");
    assert_eq!(hit["report_label"], "2026-10-16");
    assert!(hit["snippet"].as_str().unwrap().contains("[采购审批]"));
    assert_eq!(hit["sources"], json!(["S001"]));
    let result = fixture.execute(&arguments("审批"));
    assert_eq!(result["total"], 7);
    assert_eq!(result["index_rebuilt"], false);
    assert!(result["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| { hit["snippet"].as_str().unwrap().contains("[审批]") }));
    assert_eq!(fixture.execute(&arguments("流程方案"))["total"], 2);
}

#[test]
fn dates_kinds_and_fragment_sources_filter_results() {
    let fixture = Fixture::sample();
    let mut args = arguments("审批");
    args.from = Some("2026-10-16".parse().unwrap());
    args.to = args.from;
    let result = fixture.execute(&args);
    assert_eq!(result["total"], 3);
    assert!(result["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| { hit["kind"] == "daily" && hit["report_date"] == "2026-10-16" }));
    args.source = Some("s001".into());
    let result = fixture.execute(&args);
    assert_eq!(result["total"], 1);
    assert_eq!(result["results"][0]["title"], "采购审批方案");
    args.source = Some("S002".into());
    assert_eq!(fixture.execute(&args)["total"], 2);
    for source in ["S00", "%", "S001_"] {
        args.source = Some(source.into());
        assert_eq!(fixture.execute(&args)["total"], 0);
    }
    args.source = None;
    args.kind = SearchKind::Weekly;
    assert_eq!(fixture.execute(&args)["total"], 0);
    args.from = None;
    args.to = None;
    let weekly = fixture.execute(&args);
    assert_eq!(weekly["total"], 1);
    assert_eq!(weekly["results"][0]["kind"], "weekly");
    assert!(weekly["results"][0]["report_date"].is_null());
    args.kind = SearchKind::Monthly;
    assert_eq!(fixture.execute(&args)["results"][0]["kind"], "monthly");
    args.kind = SearchKind::All;
    args.from = Some("2026-10-17".parse().unwrap());
    assert_eq!(fixture.execute(&args)["total"], 1);
    args.from = None;
    args.to = Some("2026-10-15".parse().unwrap());
    assert_eq!(fixture.execute(&args)["total"], 1);
}

#[test]
fn ordering_limit_and_json_and_text_shapes_are_stable() {
    let fixture = Fixture::sample();
    let mut args = arguments("审批");
    args.limit = 2;
    let result = fixture.execute(&args);
    assert_eq!(result["total"], 7);
    assert_eq!(result["results"].as_array().unwrap().len(), 2);
    assert_eq!(result["results"][0]["title"], "采购审批方案");
    for field in ["query", "total", "index_rebuilt", "results"] {
        assert!(result.get(field).is_some());
    }
    for hit in result["results"].as_array().unwrap() {
        for field in [
            "kind",
            "report_label",
            "report_date",
            "title",
            "snippet",
            "sources",
        ] {
            assert!(hit.get(field).is_some(), "missing {field}");
        }
        assert!(hit["sources"].is_array());
    }
    assert_eq!(
        serde_json::from_str::<Value>(&search::render(&result, Format::Json)).unwrap(),
        result
    );
    let text = search::render(&result, Format::Text);
    assert!(text.contains("2026-10-16 · 日报 · 采购审批方案"));
    assert!(text.contains("[审批]"));
    assert!(text.contains("来源：S001"));
    let all = fixture.execute(&arguments("审批"));
    let hits = all["results"].as_array().unwrap();
    assert_eq!(&hits[..2], result["results"].as_array().unwrap());
    assert!(hits.iter().any(|hit| hit["kind"] == "weekly"));
    assert!(hits.iter().any(|hit| hit["kind"] == "monthly"));
    fixture.put("weekly", "2026-W41", json!({"completed_work": "审批事项"}));
    args.kind = SearchKind::Weekly;
    let weekly = fixture.execute(&args);
    assert_eq!(weekly["results"][0]["report_label"], "2026-W41");
    assert_eq!(weekly["results"][1]["report_label"], "2026-W42");
    let empty = fixture.execute(&arguments("从未出现的关键词"));
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["results"], json!([]));
    assert!(search::render(&empty, Format::Text).contains("未找到"));
}

#[test]
fn snippets_follow_rank_order_across_batches() {
    let fixture = Fixture::new();
    for day in 1..=12 {
        fixture.put(
            "daily",
            &format!("2026-10-{day:02}"),
            json!({"work_summary": "before batchmatch after"}),
        );
    }
    let mut query = arguments("batchmatch");
    query.limit = 12;
    let found = fixture.execute(&query);
    assert_eq!(found["total"], 12);
    for (index, hit) in found["results"].as_array().unwrap().iter().enumerate() {
        assert_eq!(hit["report_date"], format!("2026-10-{:02}", 12 - index));
        assert_eq!(hit["snippet"], "before [batchmatch] after");
    }
}

#[test]
fn date_bounds_still_filter_interleaved_replacements_and_preserve_ranked_pages() {
    let fixture = Fixture::managed();
    let db = fixture.database();
    for day in 1..=4 {
        Fixture::managed_daily(&db, &format!("2026-10-{day:02}"), "初始记录");
    }
    fixture.execute(&reindex());
    for day in [1, 4, 3] {
        let items: Vec<_> = (0..13)
            .map(|i| {
                json!({
                    "text":format!("审批 记录 {day}-{i:02}"),
                    "source_ids":[if i % 2 == 0 { "left" } else { "right" }]
                })
            })
            .collect();
        let raw = json!({
            "sources":["left","right"], "content":{"matters":items}
        });
        db.execute(
            "UPDATE daily_reports SET raw_json=? WHERE date=?",
            params![raw.to_string(), format!("2026-10-{day:02}")],
        )
        .unwrap();
        fixture.execute(&arguments("审批"));
    }
    let mut args = SearchArgs {
        from: Some("2026-10-01".parse().unwrap()),
        to: Some("2026-10-03".parse().unwrap()),
        source: Some("s001".into()),
        limit: 500,
        ..arguments("审批 记录")
    };
    for phrase in [false, true] {
        args.phrase = phrase;
        let all = fixture.execute(&args);
        let hits = all["results"].as_array().unwrap();
        assert_eq!(all["total"], 14);
        for (i, hit) in hits.iter().enumerate() {
            let day = if i < 7 { 3 } else { 1 };
            assert_eq!(hit["report_date"], format!("2026-10-{day:02}"));
            assert!(hit["snippet"]
                .as_str()
                .unwrap()
                .contains(&format!("{day}-{:02}", i % 7 * 2)));
        }
        for limit in [0, 1, 7, 8, 9, 14, 15, 501] {
            args.limit = limit;
            let page = fixture.execute(&args);
            assert_eq!(page["total"], 14);
            assert_eq!(
                page["results"].as_array().unwrap(),
                &hits[..limit.clamp(1, 14) as usize]
            );
            assert_eq!(page["source_rows_read"], 0);
        }
    }
    args.from = Some("2026-10-04".parse().unwrap());
    assert_eq!(fixture.execute(&args)["total"], 0);
}

#[test]
fn large_date_filters_count_past_the_page_and_reach_the_last_fragment() {
    let fixture = Fixture::managed();
    let date = "2026-10-15";
    let db = fixture.database();
    Fixture::managed_daily(&db, date, "seed");
    let mut items = vec!["共同记录"; 4096];
    items.push("共同记录尾部唯一");
    db.execute(
        "UPDATE daily_reports SET raw_json=? WHERE date=?",
        params![json!({"overview": items}).to_string(), date],
    )
    .unwrap();
    let mut args = SearchArgs {
        from: Some(date.parse().unwrap()),
        to: Some(date.parse().unwrap()),
        limit: u32::MAX,
        ..arguments("共同")
    };
    let all = fixture.execute(&args);
    assert_eq!(all["total"], 4097);
    assert_eq!(all["results"].as_array().unwrap().len(), 500);
    args.query = Some("尾部唯一".into());
    args.phrase = true;
    let tail = fixture.execute(&args);
    assert_eq!(tail["total"], 1);
    assert_eq!(tail["source_rows_read"], 0);
    assert!(tail["results"][0]["snippet"]
        .as_str()
        .unwrap()
        .contains("[尾部唯一]"));
}

#[test]
fn ranking_keeps_report_order_at_a_tied_cutoff() {
    let fixture = Fixture::new();
    let body = "before ranktoken after";
    for (kind, key) in [
        ("daily", "2026-10-10"),
        ("weekly", "2026-W43"),
        ("monthly", "2026-11"),
    ] {
        fixture.put(kind, key, json!({"completed_work": body}));
    }
    fixture.put(
        "daily",
        "2026-10-11",
        json!({"completed_work": body, "work_summary": body}),
    );
    fixture.put(
        "daily",
        "2026-10-12",
        json!({"completed_work": "ranktoken ranktoken ranktoken ranktoken"}),
    );
    let order = [
        ("2026-10-12", "完成工作"),
        ("2026-10-11", "完成工作"),
        ("2026-10-11", "工作总结"),
        ("2026-10-10", "完成工作"),
        ("2026-W43", "完成工作"),
        ("2026-11", "完成工作"),
    ];
    let mut args = arguments("ranktoken");
    for phrase in [false, true] {
        args.phrase = phrase;
        for limit in [2, 6] {
            args.limit = limit;
            let found = fixture.execute(&args);
            assert_eq!(found["total"], 6);
            let hits = found["results"].as_array().unwrap();
            assert_eq!(hits.len(), limit as usize);
            for (hit, (label, title)) in hits.iter().zip(order) {
                assert_eq!(hit["report_label"], label);
                assert_eq!(hit["title"], title);
            }
        }
    }
}

#[test]
fn rank_ties_follow_the_index_text_encoding() {
    for encoding in ["UTF-8", "UTF-16le", "UTF-16be"] {
        let fixture = Fixture::new();
        fixture
            .index()
            .pragma_update(None, "encoding", encoding)
            .unwrap();
        for label in ["2026-A", "2026-Ā", "2026-\u{e123}", "2026-😀"] {
            fixture.put("daily", label, json!({"completed_work": "ranktoken"}));
        }
        let mut args = arguments("ranktoken");
        args.limit = 2;
        let found = fixture.execute(&args);
        let index = fixture.index();
        let mut order = index
            .prepare("SELECT report_key FROM fragments ORDER BY report_key DESC LIMIT 2")
            .unwrap();
        let expected = order
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(found["total"], 4);
        let actual: Vec<_> = found["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["report_label"].as_str().unwrap())
            .collect();
        assert_eq!(actual, expected, "{encoding}");
    }
}

#[test]
fn reindex_updates_metadata_and_deleted_index_is_recoverable() {
    let fixture = Fixture::sample();
    let result = fixture.execute(&reindex());
    assert_eq!(
        result,
        json!({
            "index_rebuilt": true, "source_rows_read": 5, "source_count": 5,
            "indexed_fragments": 9, "skipped_reports": 0
        })
    );
    assert!(search::render(&result, Format::Text).contains("建立 9 个片段"));
    let meta = fixture.meta();
    assert_eq!(meta["schema_version"], "7");
    assert_eq!(meta["source_count"], "5");
    assert_eq!(meta["source_max_updated_at"], "2026-10-17T10:00:00Z");
    assert_eq!(meta["indexed_fragments"], "9");
    assert_eq!(meta["skipped_reports"], "0");
    fixture
        .index()
        .execute(
            "UPDATE index_meta SET value='6' WHERE key='schema_version'",
            [],
        )
        .unwrap();
    assert_eq!(fixture.execute(&arguments("审批"))["index_rebuilt"], true);
    assert_eq!(fixture.meta()["schema_version"], "7");
    fixture
        .index()
        .execute(
            "UPDATE index_meta SET value='0' WHERE key='schema_version'",
            [],
        )
        .unwrap();
    assert_eq!(fixture.execute(&arguments("审批"))["index_rebuilt"], true);
    assert_eq!(fixture.meta()["schema_version"], "7");
    assert_eq!(fixture.execute(&reindex())["index_rebuilt"], true);
    assert_eq!(fixture.execute(&arguments("审批"))["index_rebuilt"], false);
    let index = fixture.config.paths.db_dir.join("report_search.sqlite3");
    fs::remove_file(&index).unwrap();
    let result = fixture.execute(&arguments("审批"));
    assert_eq!(result["index_rebuilt"], true);
    assert_eq!(result["total"], 7);
    assert!(index.is_file());
}

#[test]
fn older_row_replacement_and_deletion_refresh_only_its_fragments() {
    let fixture = Fixture::sample();
    fixture.execute(&reindex());
    let unchanged_rowids = || -> Vec<i64> {
        fixture
            .index()
            .prepare("SELECT id FROM fragments WHERE report_key != '2026-10-15' ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let before = unchanged_rowids();
    let max = fixture.meta()["source_max_updated_at"].clone();
    fixture.put_raw(
        "daily",
        "2026-10-15",
        r#"{"work_summary":"此前日报补记实付差额"}"#,
        "2026-10-15T10:00:00Z",
    );
    let result = fixture.execute(&arguments("实付差额"));
    assert_eq!(result["total"], 1);
    assert_eq!(result["index_rebuilt"], true);
    assert_eq!(fixture.meta()["source_max_updated_at"], max);
    assert_eq!(unchanged_rowids(), before);
    assert_eq!(
        fixture.execute(&arguments("实付差额"))["index_rebuilt"],
        false
    );
    fixture
        .database()
        .execute("DELETE FROM daily_reports WHERE date='2026-10-15'", [])
        .unwrap();
    assert_eq!(fixture.execute(&arguments("实付差额"))["total"], 0);
    assert_eq!(unchanged_rowids(), before);
}

#[test]
fn replacement_by_unreadable_text_keeps_a_zero_fragment_registration_until_removal() {
    let fixture = Fixture::managed();
    let source = fixture.database();
    let date = "2026-10-12";
    Fixture::managed_daily(&source, date, "旧检索记录");
    fixture.execute(&reindex());
    let entries = || -> Vec<(String, i64)> {
        fixture.index().prepare("SELECT raw_sha256,fragments FROM indexed_reports WHERE kind='daily' AND report_key=?").unwrap()
            .query_map([date], |row| row.try_into()).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let initial = entries();
    assert_eq!(initial[0].1, 1);
    let corrupt = || {
        source
            .execute(
                "UPDATE daily_reports SET raw_json='{broken' WHERE date=?",
                [date],
            )
            .unwrap()
    };
    corrupt();
    let result = fixture.execute(&arguments("旧检索记录"));
    assert_eq!(result["total"], 0);
    assert_eq!(result["source_rows_read"], 1);
    assert_eq!(
        entries(),
        vec![(
            "be302461cda285db3ed2d45fb767b23e08ca8808b35a638009937df22b332d73".into(),
            0
        )]
    );
    assert_eq!(fixture.meta()["skipped_reports"], "1");
    assert_eq!(
        fixture.execute(&arguments("旧检索记录"))["source_rows_read"],
        0
    );
    Fixture::managed_daily(&source, date, "旧检索记录");
    assert_eq!(fixture.execute(&arguments("旧检索记录"))["total"], 1);
    assert_eq!(entries(), initial);
    assert_eq!(fixture.meta()["skipped_reports"], "0");
    corrupt();
    assert_eq!(fixture.execute(&arguments("旧检索记录"))["total"], 0);
    assert_eq!(fixture.meta()["skipped_reports"], "1");
    source
        .execute("DELETE FROM daily_reports WHERE date=?", [date])
        .unwrap();
    assert_eq!(fixture.execute(&arguments("旧检索记录"))["total"], 0);
    assert!(entries().is_empty());
    assert_eq!(fixture.meta()["source_count"], "0");
    assert_eq!(fixture.meta()["skipped_reports"], "0");
    assert_eq!(
        fixture.execute(&arguments("旧检索记录"))["source_rows_read"],
        0
    );
}

#[test]
fn changed_row_counts_and_timestamps_automatically_rebuild() {
    let fixture = Fixture::sample();
    fixture.execute(&arguments("审批"));
    fixture.put(
        "daily",
        "2026-10-14",
        json!({"work_summary": "审批补充事项"}),
    );
    let result = fixture.execute(&arguments("审批"));
    assert_eq!(result["index_rebuilt"], true);
    assert_eq!(result["total"], 8);
    assert_eq!(fixture.meta()["source_count"], "6");
    fixture.put_raw(
        "monthly",
        "2026-10",
        &json!({"overview": "审批月度总结"}).to_string(),
        "2030-01-01T00:00:00Z",
    );
    fixture.execute(&arguments("审批"));
    fixture.put_raw(
        "daily",
        "2026-10-14",
        &json!({"work_summary": "重新整理流程"}).to_string(),
        "2026-10-18T00:00:00Z",
    );
    let result = fixture.execute(&arguments("审批"));
    assert_eq!(result["index_rebuilt"], true);
    assert_eq!(result["total"], 7);
    assert_eq!(
        fixture.meta()["source_max_updated_at"],
        "2030-01-01T00:00:00Z"
    );
    assert_eq!(fixture.execute(&arguments("审批"))["index_rebuilt"], false);
}

#[test]
fn malformed_empty_and_null_reports_are_skipped() {
    let fixture = Fixture::sample();
    fixture.put_raw("daily", "2026-10-13", "{broken", "2026-10-17T10:00:00Z");
    fixture.put("daily", "2026-10-12", json!({"content": {"overview": []}}));
    fixture
        .database()
        .execute(
            "INSERT INTO daily_reports(date,raw_json) VALUES ('2026-10-11',NULL)",
            [],
        )
        .unwrap();
    let summary = fixture.execute(&reindex());
    assert_eq!(summary["source_count"], 8);
    assert_eq!(summary["skipped_reports"], 3);
    assert_eq!(fixture.meta()["skipped_reports"], "3");
    assert_eq!(fixture.execute(&arguments("审批"))["total"], 7);
}

#[test]
fn frozen_numbers_and_private_json_keys_preserve_search_coverage() {
    let fixture = Fixture::new();
    fixture.put_raw(
        "daily",
        "2026-10-13",
        r#"{"work_summary":"retained term","metadata":{"range":1e400,"\u0000key":1}}"#,
        "2026-10-17T10:00:00Z",
    );
    fixture.put_raw(
        "daily",
        "2026-10-14",
        r#"{"$serde_json::private::RawValue":"{\"work_summary\":\"injected term\"}"}"#,
        "2026-10-17T10:00:00Z",
    );
    assert_eq!(fixture.execute(&arguments("retained"))["total"], 1);
    assert_eq!(fixture.execute(&arguments("injected"))["total"], 0);
}

#[test]
fn large_legacy_reports_keep_searchable_sections_and_source_labels() {
    let fixture = Fixture::new();
    let body = format!(
        r#"{{
            "schema_version":4,
            "sources":[{{"source_id":"budget","relative_path":"quarterly  budget.xlsx","excerpt":"{}"}}],
            "content":{{"matters":[{{"title":"review","text":"monthly details","source_ids":["budget"]}}]}}
        }}"#,
        "discarded".repeat(1024 * 1024)
    );
    fixture.put_raw("daily", "2026-10-13", &body, "2026-10-17T10:00:00Z");

    let query = arguments("details");
    let found = fixture.execute(&query);
    assert_eq!(found["total"], 1);
    assert_eq!(found["results"][0]["sources"], json!(["S001"]));
    assert_eq!(fixture.execute(&arguments("discarded"))["total"], 0);
    let mut phrase = arguments("quarterly  budget.xlsx");
    phrase.phrase = true;
    assert_eq!(fixture.execute(&phrase)["total"], 1);
}

#[test]
fn large_legacy_projection_refreshes_unmanaged_indexes_once() {
    let date = "2026-10-13";
    let raw = json!({"overview":["旧包漏项"],"extra":"x".repeat(8 * 1024 * 1024)}).to_string();
    for mode in ["WAL", "DELETE"] {
        let fixture = Fixture::new();
        let db = fixture.database();
        db.pragma_update(None, "journal_mode", mode).unwrap();
        fixture.put("daily", date, json!({}));
        fixture.execute(&reindex());
        fixture.put_raw("daily", date, &raw, "fixed");
        fixture
            .index()
            .execute(
                "UPDATE indexed_reports SET raw_sha256=?",
                [ai_daily_report::infra::json::digest(raw.as_bytes())],
            )
            .unwrap();
        let query = arguments("旧包漏项");
        assert_eq!(fixture.execute(&query)["total"], 1, "{mode}");
        let warm = fixture.execute(&query);
        assert_eq!(warm["index_rebuilt"], false);
        assert_eq!(
            warm["source_rows_read"],
            u64::from(mode == "WAL" || !cfg!(windows))
        );
    }
}

#[test]
fn large_legacy_projection_repairs_v7_without_changing_unrelated_fragments() {
    let fixture = Fixture::managed();
    let db = fixture.database();
    db.execute_batch("PRAGMA journal_mode=WAL").unwrap();
    let big = "2026-10-13";
    let small = "2026-10-14";
    let raw = json!({
        "schema_version":2,
        "sources":[{"source_id":"src","relative_path":"legacy  source.md"}],
        "summary_items":[{"text":"oldsummary","source_ids":["src"]}],
        "verification_items":["oldcheck"],
        "overview":["oldoverview"],
        "matters":["oldmatters"],
        "pending":["oldpending"],
        "work_summary":"unchanged",
        "metadata":"x".repeat(8 * 1024 * 1024)
    })
    .to_string();
    Fixture::managed_daily(&db, big, "unchanged");
    Fixture::managed_daily(&db, small, "stable");
    fixture.execute(&reindex());
    let index = fixture.index();
    let other_id = || {
        index
            .query_one(
                "SELECT id FROM fragments WHERE report_key=?",
                [small],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    let stable_id = other_id();
    db.execute(
        "UPDATE daily_reports SET raw_json=? WHERE date=?",
        params![raw, big],
    )
    .unwrap();
    let revision = Fixture::managed_revision(&db);
    index
        .execute(
            "UPDATE index_meta SET value=? WHERE key='source_revision'",
            [revision],
        )
        .unwrap();
    index
        .execute(
            "INSERT INTO indexed_reports(kind,report_key,raw_sha256,fragments)
             VALUES ('daily',?2,?1,1)
             ON CONFLICT(kind,report_key) DO UPDATE SET raw_sha256=excluded.raw_sha256",
            params![ai_daily_report::infra::json::digest(raw.as_bytes()), big],
        )
        .unwrap();
    let repaired = fixture.execute(&arguments("oldsummary"));
    assert_eq!(repaired["total"], 1);
    assert_eq!(repaired["index_rebuilt"], true);
    assert_eq!(repaired["results"][0]["sources"], json!(["S001"]));
    assert_eq!(other_id(), stable_id);
    for term in [
        "oldsummary",
        "oldcheck",
        "oldoverview",
        "oldmatters",
        "oldpending",
        "unchanged",
    ] {
        let hit = fixture.execute(&SearchArgs {
            phrase: true,
            ..arguments(term)
        });
        assert_eq!(hit["total"], 1, "{term}");
        assert_eq!(hit["index_rebuilt"], false);
        assert_eq!(hit["source_rows_read"], 0);
    }
    assert_eq!(fixture.execute(&reindex())["indexed_fragments"], 7);
}

#[test]
fn checked_revision_is_only_valid_for_the_index_and_source_that_were_checked() {
    let f = Fixture::managed();
    let date = "2026-10-14";
    let db = f.database();
    Fixture::managed_daily(&db, date, "small");
    f.execute(&reindex());
    let index = f.index();
    let initial = f.meta()["source_revision"].clone();
    assert_eq!(f.meta()["checked_revision"], initial);
    let raw = json!({"summary_items":["large-marker"],"extra":"x".repeat(8*1024*1024)}).to_string();
    db.execute("UPDATE daily_reports SET raw_json=?", [&raw])
        .unwrap();
    let now = Fixture::managed_revision(&db);
    assert_ne!(initial, now);
    for attempt in 0..2 {
        index
            .execute(
                "UPDATE index_meta SET value=? WHERE key='source_revision'",
                [&now],
            )
            .unwrap();
        index
            .execute(
                "UPDATE indexed_reports SET raw_sha256=?",
                [ai_daily_report::infra::json::digest(raw.as_bytes())],
            )
            .unwrap();
        let result = f.execute(&arguments("large-marker"));
        assert_eq!(result["source_rows_read"], 1, "writer {attempt}");
        assert_eq!(result["total"], 1);
        let after = f.meta();
        assert_eq!(after["source_revision"], format!("{now}:daily2"));
        assert_eq!(after["checked_revision"], after["source_revision"]);
        assert_eq!(f.execute(&arguments("large-marker"))["source_rows_read"], 0);
    }
    Fixture::managed_daily(&db, date, "small again");
    assert_eq!(f.execute(&arguments("small"))["total"], 1);
    assert!(!f.meta()["checked_revision"].ends_with(":daily2"));
}

#[test]
fn reindex_preserves_unknown_tables_even_when_names_look_like_search_tables() {
    for ddl in [
        "PRAGMA application_id=1885433964",
        "PRAGMA user_version=31",
        "PRAGMA page_size=16384; PRAGMA auto_vacuum=FULL; PRAGMA user_version=1",
        "CREATE TABLE fragments(dummy TEXT); INSERT INTO fragments VALUES('keep')",
        "CREATE TABLE index_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO index_meta VALUES('schema_version','7');
         CREATE VIRTUAL TABLE report_search USING fts5(customer);
         INSERT INTO report_search VALUES('keep')",
        "CREATE TABLE index_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO index_meta VALUES('schema_version','7');
         CREATE VIRTUAL TABLE report_phrases USING fts5(literals,tokenize='trigram');
         INSERT INTO report_phrases VALUES('keep')",
        "CREATE TABLE indexed_reports(kind TEXT,report_key TEXT,raw_sha256 TEXT,fragments INTEGER,
            PRIMARY KEY(kind,report_key)); INSERT INTO indexed_reports VALUES('custom','keep','ok',0)",
    ] {
        let f=Fixture::managed();
        f.index().execute_batch(ddl).unwrap();
        let path=f.config.search_db_path();
        let before=fs::read(&path).unwrap();
        for request in [arguments("needle"), reindex()] {
            let result=search::execute(&f.config,&request);
            assert!(fs::read(&path).unwrap()==before,"{ddl}");
            assert_eq!(result.unwrap_err().code,"SEARCH_INDEX_ERROR");
        }
    }
}

#[test]
fn foreign_or_ambiguous_index_files_are_never_modified() {
    for ddl in [
        "CREATE TABLE DAILY_REPORTS(date TEXT,raw_json TEXT)",
        "CREATE TABLE Weekly_Reports(period TEXT)",
        "CREATE TABLE customer_orders(key TEXT)",
        "CREATE TABLE index_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO index_meta VALUES('schema_version','7')",
        "CREATE TABLE indexed_reports(id INTEGER)",
    ] {
        let f = Fixture::managed();
        let path = f.config.search_db_path();
        f.index()
            .execute_batch(&format!(
                "{ddl};
            CREATE TABLE fragments(dummy TEXT); INSERT INTO fragments VALUES('keep');"
            ))
            .unwrap();
        let bytes = fs::read(&path).unwrap();
        for q in [arguments("needle"), reindex()] {
            let result = search::execute(&f.config, &q);
            assert!(fs::read(&path).unwrap() == bytes, "{ddl}");
            assert_eq!(result.unwrap_err().code, "SEARCH_INDEX_ERROR");
        }
    }
}

#[test]
fn interrupted_index_write_recovers_before_the_first_read() {
    const CHILD: &str = "DAILY_TEST_SEARCH_HOT_JOURNAL";
    if let Some(dir) = std::env::var_os(CHILD) {
        let path = std::path::PathBuf::from(dir).canonicalize().unwrap();
        assert!(path.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        let index = Connection::open(path.join("report_search.sqlite3")).unwrap();
        index
            .execute_batch(
                "PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;
            PRAGMA cache_size=3; BEGIN IMMEDIATE; UPDATE index_meta SET value='uncommitted';
            CREATE TABLE interrupted(d BLOB); INSERT INTO interrupted VALUES(zeroblob(2097152))",
            )
            .unwrap();
        process::exit(0);
    }
    let f = Fixture::managed();
    Fixture::managed_daily(&f.database(), "2026-10-10", "needle");
    f.execute(&reindex());
    let before = f.meta();
    let child = process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "interrupted_index_write_recovers_before_the_first_read",
        ])
        .env(CHILD, &f.config.paths.db_dir)
        .output()
        .unwrap();
    assert!(child.status.success(), "{:?}", child.stderr);
    let journal = f.config.paths.db_dir.join("report_search.sqlite3-journal");
    assert!(fs::metadata(&journal).unwrap().len() > 512);
    let result = f.execute(&arguments("needle"));
    assert_eq!(result["total"], 1);
    assert_eq!(result["source_rows_read"], 0);
    assert_eq!(f.meta(), before);
    assert!(!journal.exists());
}

#[test]
fn mismatched_registration_and_fragment_keys_cannot_relabel_or_resurrect_text() {
    for table in ["indexed_reports", "fragments"] {
        let f = Fixture::managed();
        let db = f.database();
        Fixture::managed_daily(&db, "2026-10-10", "original");
        Fixture::managed_daily(&db, "2026-10-11", "second");
        f.execute(&reindex());
        let index = f.index();
        let damage = |key: &str| {
            index
                .execute(
                    &format!("UPDATE {table} SET report_key=? WHERE report_key='2026-10-10'"),
                    [key],
                )
                .unwrap()
        };
        assert_eq!(damage("2026-10-12"), 1);
        let query = arguments("original");
        assert_eq!(f.execute(&query)["results"][0]["report_date"], "2026-10-10");
        assert_eq!(damage("2026-10-12"), 1);
        db.execute("DELETE FROM daily_reports WHERE date='2026-10-10'", [])
            .unwrap();
        Fixture::managed_daily(&db, "2026-10-12", "original");
        for _ in 0..2 {
            let hits = f.execute(&query);
            assert_eq!(hits["total"], 1);
            assert_eq!(hits["results"][0]["report_date"], "2026-10-12");
        }
        index
            .execute(
                &format!(
                    "UPDATE {table} SET report_key='2026-10-13' WHERE report_key='2026-10-12'"
                ),
                [],
            )
            .unwrap();
        db.execute("DELETE FROM daily_reports", []).unwrap();
        assert_eq!(f.execute(&query)["total"], 0);
    }
}

#[test]
fn legacy_writer_refreshing_counts_does_not_certify_a_wrong_report_key() {
    let f = Fixture::managed();
    let db = f.database();
    Fixture::managed_daily(&db, "2026-10-10", "unchanged");
    f.execute(&reindex());
    let index = f.index();
    index
        .execute("UPDATE indexed_reports SET report_key='2026-10-11'", [])
        .unwrap();
    db.execute("DELETE FROM daily_reports", []).unwrap();
    Fixture::managed_daily(&db, "2026-10-11", "unchanged");
    let current = Fixture::managed_revision(&db);
    index.execute("INSERT OR REPLACE INTO index_meta VALUES('indexed_fragments','1'),('source_revision',?)",[current]).unwrap();
    let q = arguments("unchanged");
    assert_eq!(f.execute(&q)["results"][0]["report_date"], "2026-10-11");
    assert_eq!(f.execute(&q)["source_rows_read"], 0);
}

fn remove_verification_metadata(index: &Connection) {
    let names = index
        .prepare(
            "SELECT name FROM sqlite_schema WHERE type='trigger' AND name GLOB 'search_v7_guard_*'",
        )
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    for name in names {
        index
            .execute_batch(&format!("DROP TRIGGER {name}"))
            .unwrap();
    }
    index
        .execute("DELETE FROM index_meta WHERE key='checked_revision'", [])
        .unwrap();
}

#[test]
fn another_reader_does_not_block_a_compatible_legacy_index_query() {
    let f = Fixture::managed();
    Fixture::managed_daily(&f.database(), "2026-10-12", "needle");
    f.execute(&reindex());
    let reader = f.index();
    reader.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
    remove_verification_metadata(&reader);
    let path = f.config.search_db_path();
    let before = fs::read(&path).unwrap();
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM fragments")
        .unwrap();
    let start = Instant::now();
    let request = arguments("needle");
    let result = f.execute(&request);
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(result["total"], 1);
    assert_eq!(result["source_rows_read"], 0);
    assert_eq!(result["index_rebuilt"], false);
    assert!(fs::read(&path).unwrap() == before);
    reader.execute_batch("ROLLBACK").unwrap();
    assert!(!f.meta().contains_key("checked_revision"));
    assert_eq!(f.execute(&request)["results"], result["results"]);
    assert_eq!(f.meta()["checked_revision"], f.meta()["source_revision"]);
}

#[test]
fn legacy_literal_damage_is_repaired_before_accepting_a_revision() {
    let f = Fixture::managed();
    Fixture::managed_daily(&f.database(), "2026-10-12", "needle");
    f.execute(&reindex());
    let index = f.index();
    remove_verification_metadata(&index);
    index
        .execute("DELETE FROM literal_parts WHERE ordinal=1", [])
        .unwrap();
    let query = SearchArgs {
        phrase: true,
        ..arguments("needle")
    };
    let result = f.execute(&query);
    assert_eq!(result["total"], 1);
    assert_eq!(result["index_rebuilt"], true);
    assert_eq!(f.execute(&query)["source_rows_read"], 0);
}

#[test]
fn a_read_only_v7_without_guards_checks_the_returned_report_keys() {
    let f = Fixture::managed();
    Fixture::managed_daily(&f.database(), "2026-10-10", "needle");
    f.execute(&reindex());
    let index = f.index();
    index
        .execute_batch(
            "DROP TRIGGER search_v7_guard_fragments_UPDATE;
         DELETE FROM index_meta WHERE key='checked_revision';",
        )
        .unwrap();
    let query = arguments("needle");
    let path = f.config.search_db_path();
    for damaged in [false, true] {
        if damaged {
            index
                .execute("UPDATE fragments SET report_key='2026-10-13'", [])
                .unwrap();
        }
        let original = fs::metadata(&path).unwrap().permissions();
        let mut ro = original.clone();
        ro.set_readonly(true);
        fs::set_permissions(&path, ro).unwrap();
        let result = search::execute(&f.config, &query);
        fs::set_permissions(&path, original).unwrap();
        if damaged {
            assert_eq!(result.unwrap_err().code, "SEARCH_INDEX_ERROR");
        } else {
            assert_eq!(result.unwrap()["results"][0]["report_date"], "2026-10-10");
        }
    }
    let repaired = f.execute(&query);
    assert_eq!(repaired["results"][0]["report_date"], "2026-10-10");
    assert!(repaired["index_rebuilt"].as_bool().unwrap());
}

#[test]
fn repair_invalid_layouts_and_incomplete_literal_parts() {
    for damage in [
        "DELETE FROM literal_parts WHERE ordinal=1",
        "DELETE FROM literal_parts",
        "UPDATE literal_parts SET literal='broken' WHERE ordinal=1",
        "UPDATE fragments SET report_key='2026-10-11' WHERE report_key='2026-10-10'",
        "DROP TABLE indexed_reports; CREATE TABLE indexed_reports(kind TEXT)",
        "DROP TABLE index_meta; CREATE TABLE index_meta(legacy INTEGER)",
        "DROP TABLE report_search_data",
    ] {
        let f = Fixture::managed();
        for day in ["2026-10-10", "2026-10-11"] {
            Fixture::managed_daily(&f.database(), day, "needle");
        }
        let q = SearchArgs {
            phrase: true,
            ..arguments("needle")
        };
        for explicit in [false, true] {
            f.execute(&reindex());
            f.index().execute_batch(damage).unwrap();
            if explicit {
                f.execute(&reindex());
            }
            let result = f.execute(&q);
            assert_eq!(result["total"], 2, "{damage}");
            assert_eq!(
                result["results"][1]["report_date"], "2026-10-10",
                "{damage}"
            );
            assert_eq!(f.execute(&q)["source_rows_read"], 0);
        }
    }
}

#[test]
fn v7_search_never_writes_through_a_hard_link_to_the_source() {
    let f = Fixture::managed();
    Fixture::managed_daily(&f.database(), "2026-10-01", "needle");
    let source = f.config.reports_db_path();
    fs::hard_link(&source, f.config.search_db_path()).unwrap();
    let original = fs::read(&source).unwrap();
    for args in [arguments("needle"), reindex()] {
        let result = search::execute(&f.config, &args);
        assert!(fs::read(&source).unwrap() == original);
        assert_eq!(result.unwrap_err().code, "SEARCH_INDEX_ERROR");
    }
}

#[test]
fn v7_search_rejects_a_business_database_at_the_index_path_before_compaction() {
    let f = Fixture::managed();
    let path = f.config.search_db_path();
    fs::copy(f.config.reports_db_path(), &path).unwrap();
    let before = fs::read(&path).unwrap();
    for args in [arguments("needle"), reindex()] {
        let err = search::execute(&f.config, &args).unwrap_err();
        assert_eq!(err.code, "SEARCH_INDEX_ERROR");
        assert!(fs::read(&path).unwrap() == before);
    }
}

#[test]
fn legacy_v7_without_range_proof_reads_while_another_writer_holds_the_index() {
    let fixture = Fixture::managed();
    Fixture::managed_daily(&fixture.database(), "2026-10-01", "已提交记录");
    fixture.execute(&reindex());
    let index = fixture.index();
    index
        .execute_batch(
            "DELETE FROM index_meta WHERE key='context_ranges_revision';
         BEGIN IMMEDIATE;
         DELETE FROM index_meta WHERE key='source_revision';",
        )
        .unwrap();
    let result = search::execute(&fixture.config, &arguments("已提交记录"));
    index.execute_batch("ROLLBACK").unwrap();
    let result = result.unwrap();
    assert_eq!(result["total"], 1);
    assert_eq!(result["source_rows_read"], 0);
    assert!(!fixture.meta().contains_key("context_ranges_revision"));
    let result = fixture.execute(&arguments("已提交记录"));
    assert_eq!(result["source_rows_read"], 0);
    assert_eq!(result["index_rebuilt"], false);
    assert!(fixture.meta().contains_key("context_ranges_revision"));
}

#[test]
fn v7_search_reuses_an_ordinary_read_only_index_in_both_directions() {
    let f = Fixture::managed();
    let db = f.database();
    db.execute_batch("PRAGMA journal_mode=WAL").unwrap();
    Fixture::managed_daily(&db, "2026-10-01", "needle");
    f.execute(&reindex());
    let revision = Fixture::managed_revision(&db);
    let created = f.meta()["source_revision"].clone();
    f.index()
        .execute(
            "DELETE FROM index_meta WHERE key IN ('checked_revision','context_ranges_revision')",
            [],
        )
        .unwrap();
    f.index()
        .execute(
            "UPDATE index_meta SET value=? WHERE key='source_revision'",
            [&revision],
        )
        .unwrap();
    let path = f.config.search_db_path();
    let original = fs::metadata(&path).unwrap().permissions();
    let mut ro = original.clone();
    ro.set_readonly(true);
    fs::set_permissions(&path, ro).unwrap();
    let result = search::execute(&f.config, &arguments("needle"));
    fs::set_permissions(&path, original).unwrap();
    let result = result.unwrap();
    assert_eq!(result["source_rows_read"], 0);
    assert_eq!(result["total"], 1);
    assert_eq!(created, revision);
    assert!(!f.meta().contains_key("checked_revision"));
    assert_eq!(f.execute(&arguments("needle"))["source_rows_read"], 0);
    assert_eq!(f.meta()["checked_revision"], revision);
    assert!(f.meta().contains_key("context_ranges_revision"));
}

#[cfg(windows)]
#[test]
fn v7_search_weekly_only_index_is_still_reusable() {
    let f = Fixture::new();
    f.database()
        .execute_batch("DROP TABLE daily_reports")
        .unwrap();
    f.put("weekly", "2026-W40", json!({"completed_work":"needle"}));
    let q = arguments("needle");
    assert_eq!(f.execute(&q)["total"], 1);
    assert_eq!(f.execute(&q)["source_rows_read"], 0);
}

#[test]
fn v7_search_discards_unregistered_text_on_replacement_and_deletion() {
    let f = Fixture::managed();
    let db = f.database();
    let date = "2026-10-01";
    Fixture::managed_daily(&db, date, "obsolete");
    f.execute(&reindex());
    let index = f.index();
    index.execute("DELETE FROM indexed_reports", []).unwrap();
    Fixture::managed_daily(&db, date, "corrected");
    assert_eq!(f.execute(&arguments("obsolete"))["total"], 0);
    assert_eq!(f.execute(&arguments("corrected"))["total"], 1);
    index.execute("DELETE FROM indexed_reports", []).unwrap();
    db.execute("DELETE FROM daily_reports", []).unwrap();
    assert_eq!(f.execute(&arguments("corrected"))["total"], 0);
    assert_eq!(
        f.execute(&SearchArgs {
            phrase: true,
            ..arguments("corrected")
        })["total"],
        0
    );
}

#[test]
fn v7_search_recovers_missing_search_rows_and_date_indexes() {
    let f = Fixture::managed();
    let date = "2026-10-01";
    Fixture::managed_daily(&f.database(), date, "needle");
    let q = SearchArgs {
        from: Some(date.parse().unwrap()),
        to: Some(date.parse().unwrap()),
        ..arguments("needle")
    };
    f.execute(&reindex());
    let index = f.index();
    for name in ["fragment_report", "fragment_order"] {
        index.execute_batch(&format!("DROP INDEX {name}")).unwrap();
        assert_eq!(f.execute(&q)["total"], 1);
        f.execute(&reindex());
        assert!(index
            .prepare("SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?")
            .unwrap()
            .exists([name])
            .unwrap());
    }
    for sql in [
        "DELETE FROM fragments",
        "INSERT INTO report_search(report_search) VALUES('delete-all')",
        "INSERT INTO report_phrases(report_phrases) VALUES('delete-all')",
    ] {
        index.execute_batch(sql).unwrap();
        let hit = f.execute(&arguments("needle"));
        assert_eq!(hit["total"], 1);
        assert_eq!(hit["results"].as_array().unwrap().len(), 1);
        assert_eq!(
            f.execute(&SearchArgs {
                phrase: true,
                ..arguments("needle")
            })["total"],
            1
        );
    }
}

#[test]
fn missing_database_and_blank_queries_have_explicit_errors() {
    let (_directory, config) = configuration();
    let error = search::execute(&config, &arguments("审批")).unwrap_err();
    assert_eq!(error.code, "SEARCH_DB_MISSING");
    assert!(!config.paths.db_dir.join("report_search.sqlite3").exists());
    assert_eq!(
        search::execute(&config, &reindex()).unwrap_err().code,
        "SEARCH_DB_MISSING"
    );
    let fixture = Fixture::new();
    for query in ["", " \n\t", "　"] {
        let error = search::execute(&fixture.config, &arguments(query)).unwrap_err();
        assert_eq!(error.code, "SEARCH_QUERY_EMPTY");
    }
    assert!(!fixture
        .config
        .paths
        .db_dir
        .join("report_search.sqlite3")
        .exists());
}

#[test]
fn source_database_bytes_hash_length_and_schema_never_change() {
    let fixture = Fixture::sample();
    let path = fixture.config.paths.db_dir.join("reports.sqlite3");
    let before = fs::read(&path).unwrap();
    let digest = Sha256::digest(&before);
    fixture.execute(&arguments("采购审批"));
    fixture.execute(&arguments("审批"));
    fixture.execute(&reindex());
    let after = fs::read(&path).unwrap();
    assert_eq!(before.len(), after.len());
    assert_eq!(digest, Sha256::digest(&after));
    assert_eq!(before, after);
    let files: Vec<_> = fs::read_dir(&fixture.config.paths.db_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files.len(), 2, "{files:?}");
    let tables: Vec<String> = fixture
        .database()
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        tables,
        ["daily_reports", "monthly_reports", "weekly_reports"]
    );
}

#[test]
fn missing_tables_and_legacy_columns_are_supported() {
    let fixture = Fixture::new();
    fixture
        .database()
        .execute_batch(
            "DROP TABLE daily_reports;
         DROP TABLE weekly_reports;
         DROP TABLE monthly_reports;
         CREATE TABLE daily_reports(date TEXT PRIMARY KEY,raw_json TEXT);
         CREATE TABLE weekly_reports(week_label TEXT PRIMARY KEY);",
        )
        .unwrap();
    fixture
        .database()
        .execute(
            "INSERT INTO daily_reports(date,raw_json) VALUES (?1,?2)",
            params![
                "2026-10-16",
                json!({"work_summary": "兼容旧表审批内容"}).to_string()
            ],
        )
        .unwrap();
    let result = fixture.execute(&arguments("审批"));
    assert_eq!(result["total"], 1);
    let metadata = fixture.meta();
    assert_eq!(metadata["source_count"], "1");
    assert_eq!(metadata["source_max_updated_at"], "");
    assert_eq!(metadata["source_tables"], r#"[["daily_reports",1,null]]"#);
    assert_eq!(fixture.execute(&arguments("审批"))["index_rebuilt"], false);
    fixture
        .database()
        .execute(
            "INSERT INTO daily_reports(date,raw_json) VALUES (?1,?2)",
            params![
                "2026-10-17",
                json!({"completed_work": "新增审批内容"}).to_string()
            ],
        )
        .unwrap();
    assert_eq!(fixture.execute(&arguments("审批"))["total"], 2);
}

#[test]
fn all_period_sections_v2_and_daily_fallback_are_indexed() {
    let fixture = Fixture::new();
    fixture.put(
        "weekly",
        "2026-W42",
        json!({
            "completed_work": "一节正文", "self_growth": "二节正文",
            "improvement_actions": "三节正文", "work_summary": "四节正文",
            "next_plan": "五节正文", "support_needed": "六节正文", "other_notes": "七节正文"
        }),
    );
    fixture.put(
        "monthly",
        "2026-10",
        json!({
            "overview": "月度正文", "completed_work": "完成正文",
            "work_summary": "总结正文", "next_plan": "计划正文"
        }),
    );
    fixture.put(
        "daily",
        "2026-10-15",
        json!({
            "schema_version": 2, "summary_items": ["旧版正文"],
            "verification_items": [{"text": "核实正文"}]
        }),
    );
    fixture.put(
        "daily",
        "2026-10-16",
        json!({
            "completed_work": "兼容正文", "work_summary": "工作正文", "next_plan": "后续正文"
        }),
    );
    let result = fixture.execute(&arguments("正文"));
    assert_eq!(result["total"], 16);
    assert_eq!(fixture.execute(&reindex())["indexed_fragments"], 16);
    let mut args = arguments("正文");
    args.kind = SearchKind::Weekly;
    assert_eq!(fixture.execute(&args)["total"], 7);
    args.kind = SearchKind::Monthly;
    assert_eq!(fixture.execute(&args)["total"], 4);
    assert_eq!(fixture.execute(&arguments("工作总结"))["total"], 3);
}

#[test]
fn literal_fts_phrases_and_like_wildcards_are_escaped() {
    let fixture = Fixture::new();
    fixture.put(
        "daily",
        "2026-10-16",
        json!({
            "work_summary": "符号 100% _ \\ %_ \\% 审批 OR 确认 引用\"审批\"流程 ABC"
        }),
    );
    fixture.put(
        "daily",
        "2026-10-17",
        json!({"work_summary": "其他审批内容"}),
    );
    for query in [
        "%",
        "_",
        "\\",
        "%_",
        "\\%",
        "审批 OR 确认",
        "\"审批\"流程",
        "abc",
    ] {
        let result = fixture.execute(&arguments(query));
        assert_eq!(result["total"], 1, "{query}");
        assert_eq!(
            result["results"][0]["report_label"], "2026-10-16",
            "{query}"
        );
        assert!(
            result["results"][0]["snippet"]
                .as_str()
                .unwrap()
                .contains('['),
            "{query}"
        );
    }
    assert_eq!(fixture.execute(&arguments("审批 OR 不存在"))["total"], 0);
    assert_eq!(fixture.execute(&arguments("\"\"\""))["total"], 0);
}

#[test]
fn explicit_phrase_preserves_token_order_and_separators() {
    let fixture = Fixture::new();
    fixture.put(
        "daily",
        "2026-10-16",
        json!({"work_summary": "原记录写有预算 审批。"}),
    );
    fixture.put(
        "daily",
        "2026-10-17",
        json!({"work_summary": "审批后复核预算。"}),
    );
    assert_eq!(fixture.execute(&arguments("预算 审批"))["total"], 2);
    let mut phrase = arguments("预算 审批");
    phrase.phrase = true;
    let exact = fixture.execute(&phrase);
    assert_eq!(exact["total"], 1);
    assert_eq!(exact["results"][0]["report_date"], "2026-10-16");
}

#[test]
fn cli_phrase_requires_original_whitespace_and_one_contiguous_source_string() {
    let fixture = Fixture::new();
    for (day, separator) in [(1, " "), (2, "  "), (3, "　"), (4, "\t"), (5, "\n")] {
        fixture.put(
            "daily",
            &format!("2026-10-{day:02}"),
            json!({"work_summary":format!("原文预算{separator}审批。")}),
        );
    }
    fixture.put(
        "daily",
        "2026-10-06",
        json!({"content":{"matters":[{
            "background":{"text":"原文预算"},"details":[{"text":"审批。"}]
        }]}}),
    );
    fixture.put("daily", "2026-10-07", json!({"work_summary":"另有金额　"}));
    let phrase = |q: &str| {
        let output = fixture.cli(&["--query", q, "--phrase", "--format", "json"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert_eq!(fixture.cli_query("预算　 审批")["total"], 6);
    fixture
        .index()
        .execute_batch(
            "DROP TABLE report_phrases; UPDATE index_meta SET value='4' WHERE key='schema_version'",
        )
        .unwrap();
    for (day, separator) in [(1, " "), (2, "  "), (3, "　"), (4, "\t"), (5, "\n")] {
        let literal = format!("预算{separator}审批");
        let hits = phrase(&literal);
        assert_eq!(hits["total"], 1, "{separator:?}");
        assert_eq!(
            hits["results"][0]["report_label"],
            format!("2026-10-{day:02}")
        );
        assert!(hits["results"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains(&format!("[{literal}]")));
        if day == 1 {
            assert_eq!(hits["index_rebuilt"], true);
            assert_eq!(fixture.meta()["schema_version"], "7");
        }
    }
    assert_eq!(phrase("预算\n\n审批")["total"], 0);
    assert_eq!(phrase(" 金额　")["total"], 0);
    let trailing = phrase("额　");
    assert_eq!(trailing["query"], "额　");
    assert_eq!(trailing["total"], 1);
    assert_eq!(fixture.cli_query("审批 预算")["total"], 6);
    fixture
        .database()
        .execute("DELETE FROM daily_reports WHERE date='2026-10-02'", [])
        .unwrap();
    assert_eq!(phrase("预算  审批")["total"], 0);
}

#[test]
fn like_snippets_use_unicode_context_and_fragments_are_bounded() {
    let fixture = Fixture::new();
    fixture.put(
        "daily",
        "2026-10-16",
        json!({
            "work_summary": format!("{}审批{}", "前".repeat(60), "后".repeat(60))
        }),
    );
    let result = fixture.execute(&arguments("审批"));
    assert_eq!(
        result["results"][0]["snippet"],
        format!("…{}[审批]{}…", "前".repeat(40), "后".repeat(40))
    );
    fixture.put(
        "daily",
        "2026-10-17",
        json!({
            "content": {"overview": [format!("超长内容\n\t{}", "汉".repeat(4100))]}
        }),
    );
    assert_eq!(fixture.execute(&arguments("超长内容"))["total"], 1);
    let body: String = fixture
        .index()
        .query_row(
            "SELECT replace(body,char(31),'') FROM fragments WHERE report_key='2026-10-17'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(body.chars().count(), 4000);
    assert!(body.ends_with("…[已截断]"));
    assert!(!body.contains(['\n', '\t']));
}

#[test]
fn short_windows_count_decoded_scalars_and_keep_the_original_case() {
    let fixture = Fixture::new();
    let context = "🙂\x1e\x1f\0".repeat(10);
    for (date, text) in [
        ("2026-10-01", format!("{context}aB{context}")),
        ("2026-10-02", format!("前{context}aB{context}后")),
    ] {
        fixture.put("daily", date, json!({"work_summary": text}));
    }
    let hits = fixture.execute(&arguments("Ab"));
    assert_eq!(hits["total"], 2);
    for hit in hits["results"].as_array().unwrap() {
        let marker = if hit["report_date"] == "2026-10-01" {
            ""
        } else {
            "…"
        };
        assert_eq!(
            hit["snippet"],
            format!("{marker}{context}[aB]{context}{marker}")
        );
    }
    for text in ["\x1e", "\x1f", "\0", "🙂\x1e", "\x1f\0"] {
        let hits = fixture.execute(&arguments(text));
        assert_eq!(hits["total"], 2);
        assert!(hits["results"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains(&format!("[{text}]")));
    }
}

#[test]
fn source_validation_precedes_index_write_errors_during_rebuild() {
    let fixture = Fixture::sample();
    fixture.execute(&reindex());
    let meta = fixture.meta();
    fixture
        .database()
        .execute_batch("UPDATE weekly_reports SET updated_at=CAST(x'ff' AS TEXT)")
        .unwrap();
    fixture
        .index()
        .execute_batch(
            "CREATE TRIGGER reject_insert BEFORE INSERT ON indexed_reports
         BEGIN SELECT RAISE(ABORT,'refuse index write'); END",
        )
        .unwrap();
    assert_eq!(
        search::execute(&fixture.config, &reindex())
            .unwrap_err()
            .code,
        "SEARCH_DB_ERROR"
    );
    assert_eq!(fixture.meta(), meta);
    fixture
        .database()
        .execute_batch("UPDATE weekly_reports SET updated_at='2026-10-18'")
        .unwrap();
    assert_eq!(
        search::execute(&fixture.config, &reindex())
            .unwrap_err()
            .code,
        "SEARCH_INDEX_ERROR"
    );
    assert_eq!(fixture.meta(), meta);
}

#[test]
fn failed_revision_pair_keeps_previous_index_and_guards_until_retry() {
    let fixture = Fixture::managed();
    let source = fixture.database();
    let date = "2026-10-12";
    Fixture::managed_daily(&source, date, "原始内容");
    fixture.execute(&reindex());
    let meta = fixture.meta();
    let db = fixture.index();
    let fragment = || -> (String, String, String) {
        db.query_one("SELECT title,body,raw_sha256 FROM fragments JOIN indexed_reports USING(kind,report_key)", [], |row| row.try_into()).unwrap()
    };
    let original = fragment();
    let guards = || {
        db.prepare("SELECT sql FROM sqlite_schema WHERE type='trigger' AND name GLOB 'search_v7_guard_*' ORDER BY name")
            .unwrap().query_map([], |row| row.get::<_, String>(0)).unwrap()
            .collect::<Result<Vec<_>, _>>().unwrap()
    };
    let original_guards = guards();
    assert_eq!(original_guards.len(), 9);
    db.execute_batch(
        "CREATE TRIGGER fail_checked BEFORE INSERT ON index_meta WHEN NEW.key='checked_revision'
         BEGIN SELECT RAISE(ABORT,'verification write failed'); END;",
    )
    .unwrap();
    Fixture::managed_daily(&source, date, "修改内容");
    let request = arguments("修改内容");
    for attempt in [&request, &reindex()] {
        let error = search::execute(&fixture.config, attempt).unwrap_err();
        assert_eq!(error.code, "SEARCH_INDEX_ERROR");
        assert!(
            error.message.contains("verification write failed"),
            "{error}"
        );
        assert_eq!(fixture.meta(), meta);
        assert_eq!(fragment(), original);
        assert_eq!(guards(), original_guards);
    }
    db.execute_batch("DROP TRIGGER fail_checked").unwrap();
    let updated = fixture.execute(&request);
    assert_eq!(updated["total"], 1);
    assert_eq!(updated["source_rows_read"], 1);
    let new_meta = fixture.meta();
    assert_ne!(fragment(), original);
    assert_ne!(meta["source_revision"], new_meta["source_revision"]);
    assert_eq!(new_meta["source_revision"], new_meta["checked_revision"]);
    assert_eq!(fixture.execute(&request)["source_rows_read"], 0);
}

#[test]
fn failed_rebuild_rolls_back_fragments_and_metadata() {
    let fixture = Fixture::sample();
    fixture.execute(&arguments("审批"));
    let meta = fixture.meta();
    let old_bodies: Vec<String> = fixture
        .index()
        .prepare("SELECT body FROM fragments ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    fixture
        .index()
        .execute_batch(
            "CREATE TRIGGER fail_reindex BEFORE INSERT ON index_meta
         BEGIN SELECT RAISE(ABORT,'fixture failure'); END;",
        )
        .unwrap();
    fixture.put(
        "daily",
        "2026-10-14",
        json!({"work_summary": "新增检索内容"}),
    );
    let error = search::execute(&fixture.config, &reindex()).unwrap_err();
    assert_eq!(error.code, "SEARCH_INDEX_ERROR");
    assert_eq!(fixture.meta(), meta);
    let bodies: Vec<String> = fixture
        .index()
        .prepare("SELECT body FROM fragments ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(bodies, old_bodies);
    fixture
        .index()
        .execute_batch("DROP TRIGGER fail_reindex")
        .unwrap();
    let result = fixture.execute(&arguments("新增检索"));
    assert_eq!(result["index_rebuilt"], true);
    assert_eq!(result["total"], 1);
}

#[test]
fn execute_accepts_cli_function_pointer_and_search_options() {
    let execute: fn(&AppConfig, &SearchArgs) -> Result<Value, ReportError> = search::execute;
    let fixture = Fixture::sample();
    let query = String::from(" 采购审批 ");
    let options = search::SearchOptions {
        query: Some(query.as_str()),
        phrase: false,
        from: None,
        to: None,
        kind: SearchKind::All,
        source: None,
        limit: 20,
        reindex: false,
    };

    let args = arguments(&query);
    let from_cli = execute(&fixture.config, &args).unwrap();
    assert_eq!(from_cli["query"], "采购审批");
    assert_eq!(from_cli["total"], 1);

    let request: &dyn search::SearchRequest = &options;
    for result in [
        search::execute(&fixture.config, &Box::new(arguments(&query))),
        search::execute(&fixture.config, &Arc::new(arguments(&query))),
        search::execute(&fixture.config, &&args),
        search::execute(&fixture.config, &options),
        search::execute(&fixture.config, request),
    ] {
        let result = result.unwrap();
        assert_eq!(result["query"], from_cli["query"]);
        assert_eq!(result["total"], from_cli["total"]);
        assert_eq!(result["results"], from_cli["results"]);
    }
}

#[test]
fn cli_arguments_enforce_search_contract() {
    Cli::command().debug_assert();
    let parsed = Cli::try_parse_from(["app", "search", "--query", "审批"]).unwrap();
    let Some(Command::Search(args)) = parsed.command else {
        panic!("expected search command")
    };
    assert_eq!(args.limit, 20);
    assert_eq!(args.kind, SearchKind::All);
    assert!(matches!(args.format, Format::Text));
    assert!(Cli::try_parse_from(["app", "search", "--reindex"]).is_ok());
    for arguments in [
        vec!["app", "search"],
        vec!["app", "search", "--query", "审批", "--reindex"],
        vec!["app", "search", "--query", "审批", "--limit", "0"],
        vec!["app", "search", "--query", "审批", "--limit", "501"],
        vec!["app", "search", "--query", "审批", "--from", "2026-1-1"],
        vec!["app", "search", "--query", "审批", "--kind", "other"],
    ] {
        assert!(Cli::try_parse_from(&arguments).is_err(), "{arguments:?}");
    }
    assert!(Cli::try_parse_from([
        "app",
        "search",
        "--query",
        "审批",
        "--limit",
        "500",
        "--kind",
        "daily",
        "--from",
        "2026-10-16",
        "--to",
        "2026-10-17",
        "--source",
        "S001",
        "--format",
        "json"
    ])
    .is_ok());
}

#[test]
fn cli_search_outputs_text_json_and_reindex_without_opening_app() {
    let fixture = Fixture::sample();
    let before = fs::read(fixture.config.paths.db_dir.join("reports.sqlite3")).unwrap();
    for arguments in [
        vec![],
        vec!["--query", "审批", "--limit", "0"],
        vec!["--query", "审批", "--reindex"],
        vec!["--query", "审批", "--from", "2026-1-1"],
    ] {
        let output = fixture.cli(&arguments);
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
    }
    assert!(fixture.cli(&["--help"]).status.success());
    for arguments in [
        vec!["--config-dir", "search", "daily", "--regenerate"],
        vec!["--config-dir=search", "daily", "--regenerate"],
    ] {
        let output = command::isolated(
            env!("CARGO_BIN_EXE_ai-daily-report"),
            fixture.directory.path(),
        )
        .current_dir(fixture.directory.path())
        .args(&arguments)
        .output()
        .unwrap();
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
    }
    let output = fixture.cli(&["--query", "采购审批", "--format", "json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["total"], 1);
    let output = fixture.cli(&["--query", "审批", "--limit", "1"]);
    assert!(output.status.success());
    assert!(String::from_utf8(output.stdout).unwrap().contains("[审批]"));
    let output = fixture.cli(&["--reindex", "--format", "json"]);
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["indexed_fragments"], 9);
    let output = fixture.cli(&["--query", "　"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("SEARCH_QUERY_EMPTY"));
    assert_eq!(
        before,
        fs::read(fixture.config.paths.db_dir.join("reports.sqlite3")).unwrap()
    );
    assert!(!fixture.config.paths.db_dir.join("runs.sqlite3").exists());
    assert!(!fixture.config.paths.db_dir.join("scanner.sqlite3").exists());
}

#[cfg(any(unix, windows))]
#[test]
fn redirected_databases_are_rejected_before_search_or_reindex() {
    for (source, code) in [(true, "SEARCH_DB_ERROR"), (false, "SEARCH_INDEX_ERROR")] {
        let fixture = Fixture::sample();
        fixture.execute(&reindex());
        let path = if source {
            fixture.config.reports_db_path()
        } else {
            fixture.config.search_db_path()
        };
        let target = fixture.directory.path().join("original.sqlite3");
        fs::rename(&path, &target).unwrap();
        redirect::check_file_redirect(&target, &path, || {
            for args in [arguments("审批"), reindex()] {
                let error = search::execute(&fixture.config, &args).unwrap_err();
                assert_eq!(error.code, code);
                assert!(error.message.contains("重定向"), "{error}");
            }
        });
    }
}

#[test]
fn independent_cli_processes_reuse_a_read_only_snapshot() {
    let fixture = Fixture::managed();
    let mut db = fixture.database();
    let tx = db.transaction().unwrap();
    let first = chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
    for i in 0..240 {
        let date = first + chrono::Duration::days(i);
        Fixture::managed_daily(
            &tx,
            &date.to_string(),
            &format!("合成样本{}核查", "独立记录".repeat(512)),
        );
    }
    tx.commit().unwrap();
    drop(db);
    let path = fixture.config.paths.db_dir.join("reports.sqlite3");
    let original = fs::metadata(&path).unwrap().permissions();
    let mut ro = original.clone();
    ro.set_readonly(true);
    fs::set_permissions(&path, ro).unwrap();
    let cold = fixture.cli_query("核查");
    assert_eq!(cold["source_rows_read"], 240);
    for _ in 0..3 {
        let started = Instant::now();
        let warm = fixture.cli_query("核查");
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(warm["total"], 240);
        assert_eq!(warm["source_rows_read"], 0);
        assert_eq!(warm["index_rebuilt"], false);
        eprintln!("search warm CLI: 240 synthetic reports, 0 source rows read, {ms:.3} ms");
    }
    fs::set_permissions(path, original).unwrap();
}

#[test]
fn managed_search_triggers_match_the_stored_v1_definitions() {
    let fixture = Fixture::managed();
    let definitions: String = fixture
        .database()
        .query_row(
            "SELECT group_concat(sql, char(10)) FROM (
            SELECT sql FROM sqlite_schema WHERE type='trigger' AND name GLOB 'search_revision_*'
            ORDER BY name
        )",
            [],
            |row| row.get(0),
        )
        .unwrap();
    // Older managed databases retain these exact SQLite definitions.
    assert_eq!(
        ai_daily_report::infra::json::digest(definitions.as_bytes()),
        "40898dcc58b3259f7eef1e771f2c42937aaa08707a8ff817fd28e6c580acd030",
    );
}

#[test]
fn wal_revisions_follow_commits_rollbacks_all_tables_and_trigger_loss() {
    let fixture = Fixture::managed();
    let mut db = fixture.database();
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    Fixture::managed_daily(&db, "2026-10-10", "原有材料");
    assert_eq!(fixture.cli_query("原有")["total"], 1);
    let tx = db.transaction().unwrap();
    Fixture::managed_daily(&tx, "2026-10-10", "替换材料");
    assert_eq!(fixture.cli_query("替换")["total"], 0);
    tx.rollback().unwrap();
    assert_eq!(fixture.cli_query("原有")["source_rows_read"], 0);
    Fixture::managed_daily(&db, "2026-10-10", "替换材料");
    assert_eq!(fixture.cli_query("替换")["total"], 1);
    db.execute_batch(
        "INSERT INTO weekly_reports(week_label,date_range,completed_work,self_growth,improvement_actions,work_summary,next_plan,support_needed,other_notes,raw_json)
         VALUES ('2026-W41','','','','','','','','','{\"work_summary\":\"替换材料\"}');
         INSERT INTO monthly_reports(year_month,overview,completed_work,work_summary,next_plan,raw_json)
         VALUES ('2026-10','','','','','{\"work_summary\":\"替换材料\"}');",
    ).unwrap();
    assert_eq!(fixture.cli_query("替换")["total"], 3);
    db.execute_batch(
        "DELETE FROM weekly_reports; DELETE FROM monthly_reports; DELETE FROM daily_reports;",
    )
    .unwrap();
    assert_eq!(fixture.cli_query("替换")["total"], 0);
    Fixture::managed_daily(&db, "2026-10-10", "待核记录");
    fixture.cli_query("待核");
    let trigger: String = db
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE name='search_revision_daily_reports_update'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    db.execute_batch("DROP TRIGGER search_revision_daily_reports_update")
        .unwrap();
    Fixture::managed_daily(&db, "2026-10-10", "人工改写");
    db.execute_batch(&trigger).unwrap();
    assert_eq!(fixture.cli_query("人工改写")["total"], 1);
    db.execute_batch("DROP TRIGGER search_revision_daily_reports_update")
        .unwrap();
    let legacy = fixture.cli_query("人工改写");
    assert_eq!(legacy["source_rows_read"], 1);
    assert_eq!(fixture.cli_query("人工改写")["source_rows_read"], 1);
}

#[test]
fn rebuilding_missing_search_triggers_refreshes_only_the_revision() {
    let fixture = Fixture::managed();
    let db = fixture.database();
    let metadata = || {
        db.query_row(
            "SELECT d.value,r.value FROM report_metadata d,report_metadata r
             WHERE d.key='search_database_id_v1' AND r.key='search_revision_v1'",
            [],
            |row| <(String, String)>::try_from(row),
        )
        .unwrap()
    };
    let triggers = || {
        db.prepare("SELECT name FROM sqlite_schema WHERE type='trigger' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let original = metadata();
    let names = triggers();
    assert_eq!(names.len(), 9);
    for name in &names {
        db.execute_batch(&format!("DROP TRIGGER {name}")).unwrap();
    }
    Fixture::managed_daily(&db, "2026-10-10", "changed without triggers");
    assert_eq!(metadata(), original);
    Store::open(&fixture.config.reports_db_path(), chrono::Utc::now()).unwrap();
    assert_eq!(triggers(), names);
    let repaired = metadata();
    assert_eq!(repaired.0, original.0);
    assert_ne!(repaired.1, original.1);
    Store::open(&fixture.config.reports_db_path(), chrono::Utc::now()).unwrap();
    assert_eq!(metadata(), repaired);
}

#[test]
fn wal_search_revision_requires_valid_metadata_and_recovers_after_store_reopen() {
    let fixture = Fixture::managed();
    let db = fixture.database();
    db.execute_batch("PRAGMA journal_mode=WAL").unwrap();
    Fixture::managed_daily(&db, "2026-10-10", "original baseline");
    let query = arguments("baseline");
    assert_eq!(fixture.execute(&query)["source_rows_read"], 1);
    assert_eq!(fixture.execute(&query)["source_rows_read"], 0);
    let original_revision = fixture.meta()["source_revision"].clone();

    db.execute(
        "UPDATE report_metadata SET value=? WHERE key='search_revision_v1'",
        ["A".repeat(32)],
    )
    .unwrap();
    assert_eq!(fixture.execute(&query)["source_rows_read"], 1);
    assert!(!fixture.meta().contains_key("source_revision"));

    db.execute_batch("DELETE FROM report_metadata WHERE key='search_revision_v1'")
        .unwrap();
    Fixture::managed_daily(&db, "2026-10-10", "revised baseline");
    assert_eq!(fixture.execute(&query)["source_rows_read"], 1);
    assert!(!fixture.meta().contains_key("source_revision"));

    Store::open(&fixture.config.reports_db_path(), chrono::Utc::now()).unwrap();
    let result = fixture.execute(&query);
    assert_eq!(result["source_rows_read"], 1);
    assert_eq!(result["total"], 1);
    assert!(result["results"][0]["snippet"]
        .as_str()
        .unwrap()
        .contains("revised"));
    assert_eq!(fixture.execute(&query)["source_rows_read"], 0);
    let repaired = fixture.meta()["source_revision"].clone();
    assert_ne!(repaired, original_revision);
    assert_eq!(
        repaired.split(':').next(),
        original_revision.split(':').next()
    );
}

#[test]
fn divergent_database_copies_and_concurrent_cli_rebuilds_use_one_snapshot() {
    let fixture = Fixture::managed();
    let db_path = fixture.config.paths.db_dir.join("reports.sqlite3");
    let fork_path = fixture.config.paths.db_dir.join("fork.sqlite3");
    Fixture::managed_daily(&fixture.database(), "2026-10-10", "根本");
    fs::copy(&db_path, &fork_path).unwrap();
    Fixture::managed_daily(&fixture.database(), "2026-10-10", "甲稿");
    Fixture::managed_daily(&Connection::open(&fork_path).unwrap(), "2026-10-10", "乙稿");
    assert_eq!(fixture.cli_query("甲稿")["total"], 1);
    fs::rename(fork_path, &db_path).unwrap();
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let mut jobs = Vec::new();
        for _ in 0..3 {
            jobs.push(scope.spawn(|| {
                barrier.wait();
                let result = fixture.cli_query("乙稿");
                assert_eq!(result["total"], 1);
            }));
        }
        barrier.wait();
        let output = fixture.cli(&["--reindex", "--format", "json"]);
        assert!(output.status.success());
        for job in jobs {
            job.join().unwrap();
        }
    });
    let current = fixture.cli_query("甲稿");
    assert_eq!(current["total"], 0);
    assert_eq!(current["source_rows_read"], 0);
    let mut index = fixture.index();
    let pending = index
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    pending
        .execute("DELETE FROM index_meta WHERE key='source_revision'", [])
        .unwrap();
    let concurrent_reader = fixture.cli_query("乙稿");
    assert_eq!(concurrent_reader["source_rows_read"], 0);
    assert_eq!(concurrent_reader["total"], 1);
    pending.rollback().unwrap();
}

#[test]
fn short_and_spaced_literal_phrases_rank_by_bm25_before_date_and_limit() {
    let fixture = Fixture::new();
    for (date, text) in [
        ("2026-10-10", "核查金额。核查金额。核查金额。核查金额。"),
        ("2026-10-11", "核查原始凭证。金额需要再次整理并且等待复核。"),
        ("2026-10-12", "核查缺项，另行补齐。"),
    ] {
        fixture.put("daily", date, json!({"work_summary":text}));
    }
    for (q, count) in [
        ("额", 2),
        ("核查", 3),
        ("核查　 金额", 2),
        ("核查 金", 2),
        ("核查金额", 1),
    ] {
        let mut args = arguments(q);
        args.limit = 1;
        let result = fixture.execute(&args);
        assert_eq!(result["total"], count, "{q}");
        assert_eq!(result["results"][0]["report_label"], "2026-10-10", "{q}");
        assert!(result["results"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains('['));
    }
    fixture.put(
        "daily",
        "2026-10-13",
        json!({"completed_work":"分隔\u{1f}%_\u{1e}文\u{0000}尾"}),
    );
    for q in ["\u{1f}", "\u{1e}文", "文\u{0000}尾", "%_"] {
        assert_eq!(fixture.execute(&arguments(q))["total"], 1, "{q:?}");
    }
}

#[cfg(windows)]
#[test]
fn read_only_legacy_header_is_bound_to_the_open_windows_file_identity() {
    let fixture = Fixture::new();
    let source = fixture.config.paths.db_dir.join("reports.sqlite3");
    let fork = fixture.config.paths.db_dir.join("replacement.sqlite3");
    fixture.put("daily", "2026-10-10", json!({"work_summary":"样本甲"}));
    fs::copy(&source, &fork).unwrap();
    let replace = "UPDATE daily_reports SET raw_json=? WHERE date='2026-10-10'";
    fixture
        .database()
        .execute(replace, [json!({"work_summary":"样本乙"}).to_string()])
        .unwrap();
    Connection::open(&fork)
        .unwrap()
        .execute(replace, [json!({"work_summary":"样本丙"}).to_string()])
        .unwrap();
    let fixed = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    for p in [&source, &fork] {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(fixed)
            .unwrap();
    }
    let before = fs::read(&source).unwrap();
    let other = fs::read(&fork).unwrap();
    assert_eq!(&before[..100], &other[..100]);
    assert_eq!(before.len(), other.len());
    assert_eq!(fixture.cli_query("样本乙")["source_rows_read"], 1);
    assert_eq!(fixture.cli_query("样本乙")["source_rows_read"], 0);
    fs::rename(&fork, &source).unwrap();
    assert_eq!(fixture.cli_query("样本丙")["total"], 1);
    assert_eq!(fixture.cli_query("样本乙")["total"], 0);
    assert_eq!(fs::read(source).unwrap(), other);
}

#[test]
fn failed_v3_index_upgrade_preserves_the_old_schema_and_all_data() {
    let fixture = Fixture::sample();
    let index = fixture.index();
    index
        .execute_batch(
            "CREATE TABLE index_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO index_meta VALUES ('schema_version','3');
         CREATE VIRTUAL TABLE report_search USING fts5(
           report_key UNINDEXED,kind UNINDEXED,report_label UNINDEXED,report_date UNINDEXED,
           title,body,sources UNINDEXED,tokenize='trigram');
         INSERT INTO report_search(body) VALUES ('旧索引片段');
         CREATE TRIGGER fail_upgrade BEFORE INSERT ON index_meta
         BEGIN SELECT RAISE(ABORT,'fixture failure'); END;",
        )
        .unwrap();
    assert_eq!(
        search::execute(&fixture.config, &arguments("流程"))
            .unwrap_err()
            .code,
        "SEARCH_INDEX_ERROR"
    );
    let old: String = index
        .query_row(
            "SELECT body FROM report_search WHERE report_search MATCH '旧索引'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old, "旧索引片段");
    assert_eq!(fixture.meta()["schema_version"], "3");
    index.execute_batch("DROP TRIGGER fail_upgrade").unwrap();
    assert_eq!(fixture.execute(&arguments("采购审批"))["total"], 1);
    assert_eq!(fixture.meta()["schema_version"], "7");
}

#[test]
fn exact_phrase_in_utf8_search_indexes() {
    check_phrase_index_encoding("UTF-8");
}

#[test]
fn exact_phrase_in_utf16le_search_indexes() {
    check_phrase_index_encoding("UTF-16le");
}

#[test]
fn exact_phrase_in_utf16be_search_indexes() {
    check_phrase_index_encoding("UTF-16be");
}

fn check_phrase_index_encoding(encoding: &str) {
    let day = "2026-10-14";
    let body_terms = "\x1f甲\x1f \x1f乙\x1f";
    let score = |index: &Connection| {
        index
            .query_one(
                "SELECT bm25(report_phrases,1,0) FROM report_phrases WHERE report_phrases MATCH ?",
                [format!("literals : \"{body_terms}\"")],
                |r| r.get::<_, f64>(0),
            )
            .unwrap()
    };
    for upgrade in [true, false] {
        let fixture = Fixture::new();
        let raw = json!({"work_summary":"甲 乙"}).to_string();
        fixture.put_raw("daily", day, &raw, "fixed");
        let index = fixture.index();
        index.pragma_update(None, "encoding", encoding).unwrap();
        let old_score = if upgrade {
            index.execute_batch(
                "CREATE TABLE index_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
                 INSERT INTO index_meta VALUES('schema_version','5');
                 CREATE TABLE indexed_reports(kind TEXT NOT NULL,report_key TEXT NOT NULL,
                    raw_sha256 TEXT NOT NULL,fragments INTEGER NOT NULL,PRIMARY KEY(kind,report_key)) WITHOUT ROWID;
                 CREATE VIRTUAL TABLE report_search USING fts5(report_key UNINDEXED,kind UNINDEXED,
                    report_label UNINDEXED,report_date UNINDEXED,title,body,sources UNINDEXED,
                    location UNINDEXED,title_terms,body_terms,tokenize='trigram');
                 CREATE VIRTUAL TABLE report_phrases USING fts5(literals,tokenize='trigram');",
            ).unwrap();
            index
                .execute(
                    "INSERT INTO indexed_reports VALUES('daily',?, ?,1)",
                    params![day, ai_daily_report::snapshots::digest(raw.as_bytes())],
                )
                .unwrap();
            index.execute(
                "INSERT INTO report_search VALUES(?1,'daily',?1,?1,'工作总结','甲 乙','',NULL,?2,?3)",
                params![day, "\x1f工\x1f作\x1f总\x1f结\x1f", body_terms],
            ).unwrap();
            index.execute_batch(
                "INSERT INTO report_phrases(rowid,literals) SELECT rowid,title_terms||body_terms FROM report_search",
            ).unwrap();
            Some(score(&index))
        } else {
            // Persist the requested encoding in the file while leaving its schema empty.
            index
                .execute_batch("CREATE TABLE seed(x); DROP TABLE seed")
                .unwrap();
            None
        };
        drop(index);
        let phrase = |q: &str| {
            fixture.execute(&SearchArgs {
                phrase: true,
                ..arguments(q)
            })
        };
        let hits = phrase("甲 乙");
        assert_eq!(hits["total"], 1, "{encoding} upgrade={upgrade}");
        assert_eq!(hits["index_rebuilt"], true);
        assert!(hits["results"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("[甲 乙]"));
        assert_eq!(fixture.meta()["schema_version"], "7");
        let index = fixture.index();
        assert_eq!(
            index
                .query_one("PRAGMA encoding", [], |r| r.get::<_, String>(0))
                .unwrap(),
            encoding
        );
        let part = index
            .query_one(
                "SELECT start,size,literal FROM literal_parts WHERE ordinal=1",
                [],
                |r| {
                    Ok((
                        r.get::<_, Option<i64>>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .unwrap();
        let literal = body_terms.trim_matches('\x1f');
        if encoding == "UTF-8" {
            assert_eq!(part, (Some(1), Some(literal.len() as i64), None));
        } else {
            assert_eq!(part, (None, None, Some(literal.to_owned())));
        }
        if let Some(old_score) = old_score {
            assert_eq!(score(&index), old_score);
        }
        drop(index);
        fixture.put("daily", day, json!({"work_summary":"🙂 丙"}));
        assert_eq!(phrase("甲 乙")["total"], 0);
        let hits = phrase("🙂 丙");
        assert_eq!(hits["total"], 1);
        assert!(hits["results"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("[🙂 丙]"));
    }
}

#[test]
fn ordinary_postings_match_search_content_rebuild_in_all_encodings() {
    for encoding in ["UTF-8", "UTF-16le", "UTF-16be"] {
        let fixture = Fixture::new();
        fixture
            .index()
            .execute_batch(&format!(
                "PRAGMA encoding='{encoding}'; CREATE TABLE seed(x); DROP TABLE seed"
            ))
            .unwrap();
        let first = "2026-10-14";
        let second = "2026-10-15";
        fixture.put(
            "daily",
            first,
            json!({"content":{"matters":[{"title":"A\0BC", "text":"原文\x1e0\x1f保留"}]}}),
        );
        fixture.put("daily", second, json!({"work_summary":"普通 ABC 记录"}));
        fixture.put(
            "daily",
            "2026-10-16",
            json!({"work_summary":"普通 A\0\0BC 记录"}),
        );
        let ranked = fixture.execute(&arguments("ABC"));
        assert_eq!(ranked["total"], 3, "{encoding}");
        for hit in ranked["results"].as_array().unwrap() {
            assert!(
                hit["snippet"].as_str().unwrap().contains("[ABC]"),
                "{encoding} {hit}"
            );
        }
        assert_eq!(ranked["results"][0]["report_label"], first, "{encoding}");
        assert_eq!(ranked["results"][0]["title"], "A\0BC");
        for query in ["A\0B", "\x1e0\x1f"] {
            let hit = fixture.execute(&arguments(query));
            assert_eq!(hit["total"], 1, "{encoding} {query:?}");
            assert_eq!(hit["results"][0]["report_label"], first);
        }
        let phrase = fixture.execute(&SearchArgs {
            phrase: true,
            ..arguments("ABC")
        });
        assert_eq!(phrase["total"], 1);
        assert_eq!(phrase["results"][0]["report_label"], second);
        let postings = || {
            let index = fixture.index();
            index
                .execute_batch(
                    "INSERT INTO report_search(report_search,rank) VALUES('integrity-check',1)",
                )
                .unwrap();
            let mut statement = index
                .prepare(
                    "SELECT s.id,s.sz,bm25(report_search,4,1,4,1,4,1,0)
                     FROM report_search JOIN report_search_docsize s ON s.id=report_search.rowid
                     WHERE report_search MATCH ? ORDER BY s.id",
                )
                .unwrap();
            statement
                .query_map(
                    ["{title body raw_title raw_body} : \"\x1fA\x1fB\x1fC\x1f\""],
                    |row| row.try_into(),
                )
                .unwrap()
                .collect::<rusqlite::Result<Vec<(i64, Vec<u8>, f64)>>>()
                .unwrap()
        };
        let optimized = postings();
        assert_eq!(optimized.len(), 3);
        fixture
            .index()
            .execute_batch("INSERT INTO report_search(report_search) VALUES('rebuild')")
            .unwrap();
        assert_eq!(postings(), optimized, "{encoding}");
        assert_eq!(
            fixture.execute(&arguments("ABC"))["results"],
            ranked["results"]
        );
    }
}

#[test]
fn external_postings_match_their_content_across_replacement_deletion_and_rebuild() {
    let fixture = Fixture::new();
    let first = "2026-10-14";
    let second = "2026-10-15";
    fixture.put(
        "daily",
        first,
        json!({"work_summary":"A\u{0000}BC　ÉΣ，🙂"}),
    );
    fixture.put("daily", second, json!({"work_summary":"甲  乙"}));
    assert_eq!(fixture.execute(&arguments("ABC"))["total"], 1);
    assert_eq!(fixture.execute(&arguments("A\u{0000}B"))["total"], 1);
    let check = || {
        let index = fixture.index();
        for table in ["report_search", "report_phrases"] {
            index
                .execute_batch(&format!(
                    "INSERT INTO {table}({table},rank) VALUES('integrity-check',1)"
                ))
                .unwrap();
            let content_copy: bool = index
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?)",
                    [format!("{table}_content")],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!content_copy);
        }
    };
    check();
    fixture.put("daily", first, json!({"work_summary":"新资料"}));
    assert_eq!(fixture.execute(&arguments("A\u{0000}B"))["total"], 0);
    check();
    fixture
        .database()
        .execute("DELETE FROM daily_reports WHERE date=?", [second])
        .unwrap();
    assert_eq!(fixture.execute(&arguments("乙"))["total"], 0);
    check();
    fixture.execute(&reindex());
    check();
}

#[test]
fn reopening_a_retained_unmarked_store_preserves_its_v1_schema_and_bytes() {
    let (directory, config) = configuration();
    fs::create_dir_all(&config.paths.db_dir).unwrap();
    let path = config.paths.db_dir.join("reports.sqlite3");
    let legacy = Connection::open(&path).unwrap();
    legacy
        .execute_batch(ai_daily_report::store::SCHEMA)
        .unwrap();
    legacy.execute_batch(
        "INSERT INTO report_schema_migrations VALUES (1,'fixture');
         INSERT INTO report_metadata VALUES ('scope_id','personal_work'),('timezone','Asia/Shanghai');",
    ).unwrap();
    Fixture::managed_daily(&legacy, "2026-10-10", "保留旧库");
    drop(legacy);
    let before = fs::read(&path).unwrap();
    Store::open(&path, chrono::Utc::now()).unwrap();
    let fixture = Fixture { directory, config };
    assert_eq!(fixture.cli_query("保留旧库")["total"], 1);
    assert_eq!(before, fs::read(path).unwrap());
}

fn attachment_report(
    quote: &str,
) -> (
    ai_daily_report::reports::personal::PersonalReport,
    daily_parsers::contract::SourceRange,
) {
    use ai_daily_report::{
        evidence::EvidenceRef,
        reports::{
            data::ReportSource,
            personal::{Material, PersonalReport, Selection},
        },
        snapshots::digest,
        types::{new_run_id, RunContext},
    };
    use daily_parsers::contract::{SourceRange, SourceRangeUnit};

    let context = RunContext::new(
        new_run_id(),
        chrono::Utc::now(),
        "2026-10-10".parse().unwrap(),
        "isolated".into(),
    )
    .unwrap();
    let mut source = ReportSource::user(quote, context.started_at);
    source.source_kind = "file".into();
    source.source_id = format!("src_{}", digest(b"test-block"));
    source.relative_path = Some("样本/合成表.xlsx".into());
    source.extension = Some(".xlsx".into());
    let mut range = SourceRange::new(SourceRangeUnit::SheetRow, 12, 14, Some("汇总".into()));
    range.column_start = Some(2);
    range.column_end = Some(4);
    let reference = EvidenceRef {
        source_id: source.source_id.clone(),
        version_id: "test-version".into(),
        extraction_id: "test-extraction".into(),
        unit_id: "sample-12".into(),
        side: "current".into(),
        raw_sha256: source.content_sha256.clone().unwrap(),
        unit_sha256: source.excerpt_sha256.clone(),
        quote_sha256: source.excerpt_sha256.clone(),
        quote: quote.into(),
        unit_char_start: 0,
        input_start: 0,
        input_end: quote.chars().count(),
        ranges: vec![range.clone()],
    };
    let mut selection = Selection::default();
    selection.summary.selected_chars = source.excerpt_chars;
    selection.summary.observed_files = 1;
    selection.summary.inspected_files = 1;
    selection.summary.selected_files = 1;
    selection.materials.push(Material {
        source,
        text: quote.into(),
        evidence: vec![reference],
        priority: 1,
    });
    selection.validate().unwrap();
    (
        PersonalReport::from_selection(&context, "work", &selection),
        range,
    )
}

fn shared_heading_report(
    heading: &str,
    first_quote: &str,
) -> (
    ai_daily_report::reports::personal::PersonalReport,
    daily_parsers::contract::SourceRange,
    daily_parsers::contract::SourceRange,
) {
    use ai_daily_report::{reports::personal::DETAILED_SCAN_TEMPLATE, snapshots::digest};
    let (mut report, first_range) = attachment_report(first_quote);
    let (mut second_report, mut second_range) = attachment_report("第二份的记录");
    report.schema_version = 6;
    report.sources[0].coverage_limits["personal"] =
        json!({"context":[{"text":heading,"ranges":[first_range]}]});
    let mut second = second_report.sources.remove(0);
    let mut refs = second_report.evidence.remove(&second.source_id).unwrap();
    second.source_id = format!("src_{}", digest(b"second-heading-source"));
    refs[0].source_id.clone_from(&second.source_id);
    refs[0].ranges[0].start = 22;
    refs[0].ranges[0].end = 24;
    second_range.start = 20;
    second_range.end = 21;
    second.coverage_limits["personal"] =
        json!({"context":[{"text":heading,"ranges":[second_range]}]});
    report.evidence.insert(second.source_id.clone(), refs);
    report.sources.push(second);
    report
        .render_detailed_output(DETAILED_SCAN_TEMPLATE)
        .unwrap();
    (report, first_range, second_range)
}

#[test]
fn cli_finds_shared_heading_at_current_source_range_and_only_lends_its_own_text() {
    use ai_daily_report::snapshots::digest;
    let fixture = Fixture::new();
    let heading = "双人复核后才可付款";
    let cli = |q: &str, label: &str| {
        let output = fixture.cli(&[
            "--query", q, "--phrase", "--source", label, "--format", "json",
        ]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    for first_quote in [
        "只在首份出现的余行",
        "双人复核后才可付款\n只在首份出现的余行",
    ] {
        let (mut report, first_range, second_range) = shared_heading_report(heading, first_quote);
        fixture.put("daily", &report.date, json!(report));
        let s1 = cli(heading, "S001");
        assert_eq!(s1["total"], 1);
        assert_eq!(
            s1["results"][0]["location"]["source_ranges"],
            json!([first_range])
        );
        let s2 = cli(heading, "S002");
        assert_eq!(s2["total"], 1);
        let loc = &s2["results"][0]["location"];
        assert_eq!(loc["anchor"], "s002");
        assert_eq!(loc["source_id"], report.sources[1].source_id);
        assert_eq!(loc["source_ranges"], json!([second_range]));
        assert!(loc["range"].as_str().unwrap().contains("第 20 行"));
        assert!(loc["original_link"].as_str().unwrap().ends_with("#s001-p1"));
        let attachment = report.evidence_attachment.as_mut().unwrap();
        let start = loc["line_start"].as_u64().unwrap() as usize;
        let end = loc["line_end"].as_u64().unwrap() as usize;
        assert!(attachment
            .markdown
            .lines()
            .skip(start - 1)
            .take(end - start + 1)
            .any(|s| s.contains("](#s001-p1)")));
        assert_eq!(cli("只在首份出现的余行", "S002")["total"], 0);
        assert!(attachment.markdown.contains("第 20 行"));
        attachment.markdown = attachment.markdown.replace("第 20 行", "第 99 行");
        attachment.sha256 = digest(attachment.markdown.as_bytes());
        fixture.put("daily", &report.date, json!(report));
        assert_eq!(cli(heading, "S002")["total"], 0);
    }
}

#[test]
fn published_captions_keep_both_generations_of_reference_locations() {
    use ai_daily_report::reports::personal::{DETAILED_SCAN_TEMPLATE, SCAN_TEMPLATE};
    let fixture = Fixture::new();
    let quote = "核算资料独立定位";
    let (mut report, range) = attachment_report(quote);
    let mut args = arguments(quote);
    args.source = Some("S001".into());
    for (version, template, anchor) in [
        (5, SCAN_TEMPLATE, "s001"),
        (6, DETAILED_SCAN_TEMPLATE, "s001-p1"),
    ] {
        report.schema_version = version;
        for (side, caption) in [
            ("current", "本次读取"),
            ("before", "变更前"),
            ("after", "变更后"),
        ] {
            let reference = &mut report.evidence.values_mut().next().unwrap()[0];
            reference.side = side.into();
            reference.unit_id = "行_号 · 版本".into();
            report.evidence_attachment = None;
            report.evidence_attachment = report.render_attachment(template).unwrap();
            let markdown = &report.evidence_attachment.as_ref().unwrap().markdown;
            let detail = if version == 5 {
                r"行\_号 · 版本"
            } else {
                "汇总 · 第 12–13 行，第 2–3 列"
            };
            assert!(markdown
                .lines()
                .any(|l| l == format!("{caption} · {detail}")));
            fixture.put("daily", &report.date, json!(report));
            let hits = fixture.execute(&args);
            assert_eq!(hits["total"], 1, "v{version} {side}");
            let loc = &hits["results"][0]["location"];
            assert_eq!(loc["anchor"], anchor);
            assert_eq!(loc["source_ranges"], json!([range]));
        }
    }
}

#[test]
fn repeated_quotes_use_their_own_ordinal_and_both_require_an_exact_match() {
    use ai_daily_report::{reports::personal::EvidenceAttachment, snapshots::digest};
    let fixture = Fixture::new();
    let query = "重复核对样本";
    let (mut report, first) = attachment_report(&format!("{query}\n\n{query}"));
    report.schema_version = 6;
    let refs = report.evidence.values_mut().next().unwrap();
    let original = &mut refs[0];
    original.quote = query.into();
    original.quote_sha256 = digest(query.as_bytes());
    original.unit_sha256.clone_from(&original.quote_sha256);
    original.input_end = query.chars().count();
    let mut repeated = original.clone();
    repeated.input_start = original.input_end + 2;
    repeated.input_end += repeated.input_start;
    repeated.ranges[0].start = 30;
    repeated.ranges[0].end = 32;
    let second = repeated.ranges[0].clone();
    refs.push(repeated);

    for shown in [
        query.to_string(),
        format!("{query} "),
        format!("{query}\n其它内容"),
    ] {
        // A missing context and a third reference cannot borrow the second quote's ordinal.
        let markdown = format!(
            "<a id=\"s001\"></a>\n变更前\n<a id=\"s001-p1\"></a>\n<pre><code>{shown}</code></pre>\n\
             表头、标题或单位\n[查看相同原文](#s001-p1)\n\
             变更后\n[查看相同原文](#s001-p1)\n\
             本次读取\n[查看相同原文](#s001-p1)\n"
        );
        report.evidence_attachment = Some(EvidenceAttachment {
            sha256: digest(markdown.as_bytes()),
            markdown,
        });
        report.validate().unwrap();
        fixture.put("daily", &report.date, json!(report));
        let hits = fixture.execute(&arguments(query));
        let mut locations: Vec<_> = hits["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| &hit["location"])
            .collect();
        locations.sort_by_key(|loc| loc["line_start"].as_u64());
        assert_eq!(locations.len(), if shown == query { 2 } else { 1 });
        assert_eq!(locations[0]["anchor"], "s001-p1");
        if shown == query {
            assert_eq!(locations[0]["source_ranges"], json!([first]));
            assert_eq!(locations[1]["source_ranges"], json!([second]));
            assert_eq!(locations[1]["line_start"], 7);
            assert!(locations[1]["original_link"]
                .as_str()
                .unwrap()
                .ends_with("#s001-p1"));
        } else {
            assert!(locations[0]["source_ranges"].is_null());
        }
    }
}

#[test]
fn legacy_context_skips_missing_text_without_shifting_invalid_ranges() {
    use ai_daily_report::reports::personal::DETAILED_SCAN_TEMPLATE;
    let fixture = Fixture::new();
    let (mut report, range) = attachment_report("原始数据行");
    let headings = ["缺少范围", "逆序行号", "逆序列号", "重叠坏行", "有效表头"];
    let contexts: Vec<_> = headings
        .iter()
        .map(|text| json!({"text":text,"ranges":[range]}))
        .collect();
    report.schema_version = 6;
    report.sources[0].coverage_limits["personal"] = json!({"context":contexts});
    report
        .render_detailed_output(DETAILED_SCAN_TEMPLATE)
        .unwrap();
    // 用含上下文标题的已发布附件单独验证 v5 的宽松读取规则。
    report.schema_version = 5;
    // 坏行与正常行合并后仍能产生相同标题，不能只核对显示文字。
    let mut inverted = range.clone();
    inverted.start = 13;
    inverted.end = 12;
    let mut columns = range.clone();
    columns.column_end = Some(1);
    report.sources[0].coverage_limits["personal"] = json!({"context":[
        {"ranges":[]}, {"text":"原始数据行"}, {"text":headings[0],"ranges":"invalid"},
        {"text":headings[1],"ranges":[{"unit":"sheet_row","start":2,"end":0}]},
        {"text":headings[2],"ranges":[columns]},
        {"text":headings[3],"ranges":[range,inverted]},
        {"text":headings[4],"ranges":[range]}
    ]});
    report.validate().unwrap();
    fixture.put("daily", &report.date, json!(report));
    for (index, heading) in headings.iter().enumerate() {
        let hits = fixture.execute(&arguments(heading));
        assert_eq!(hits["total"], 1, "{hits}");
        let ranges = &hits["results"][0]["location"]["source_ranges"];
        if index + 1 < headings.len() {
            assert!(ranges.is_null(), "{hits}");
        } else {
            assert_eq!(*ranges, json!([range]));
        }
    }
}

#[test]
fn legacy_v7_index_rechecks_shared_ranges_before_counting_or_lending_text() {
    use ai_daily_report::snapshots::digest;
    let fixture = Fixture::managed();
    let heading = "旧索引共享标题";
    let (mut report, _, range) = shared_heading_report(heading, "只在首份出现");
    report.schema_version = 5;
    let db = fixture.database();
    Fixture::managed_daily(&db, &report.date, "");
    let store = |value: &Value| {
        let raw = value.to_string();
        db.execute("UPDATE daily_reports SET raw_json=?", [&raw])
            .unwrap();
        digest(raw.as_bytes())
    };
    store(&json!(report));
    let mut query = arguments(heading);
    query.source = Some("S002".into());
    let valid = fixture.execute(&query);
    assert_eq!(valid["total"], 1);
    let line = valid["results"][0]["location"]["line_start"]
        .as_i64()
        .unwrap();

    // 模拟旧程序把空区间和相邻行合并后借用标题，原始哈希和修订号仍匹配。
    let mut empty = range.clone();
    empty.end = empty.start;
    let invalid = json!([range, empty]);
    report.sources[1].coverage_limits["personal"]["context"][0]["ranges"] = invalid.clone();
    report.validate().unwrap();
    let hash = store(&json!(report));
    let write_bad_location =
        |index: &Connection| {
            let count = fixture.meta()["indexed_fragments"].clone();
            assert_eq!(
            index.execute(
                "UPDATE fragments SET location=json_set(location,'$.source_ranges',json(?1))
                 WHERE json_extract(location,'$.line_start')=?2",
                params![invalid.to_string(), line],
            ).unwrap(), 1
        );
            index
                .execute(
                    "INSERT INTO index_meta VALUES('indexed_fragments',?)",
                    [count],
                )
                .unwrap();
        };
    let index = fixture.index();
    write_bad_location(&index);
    index
        .execute("UPDATE indexed_reports SET raw_sha256=?", [hash])
        .unwrap();
    index
        .execute(
            "UPDATE index_meta SET value=? WHERE key IN ('source_revision','checked_revision')",
            [Fixture::managed_revision(&db)],
        )
        .unwrap();
    index
        .execute(
            "DELETE FROM index_meta WHERE key='context_ranges_revision'",
            [],
        )
        .unwrap();
    drop(index);

    let path = fixture.config.search_db_path();
    let before = fs::read(&path).unwrap();
    let db_files = || fs::read_dir(&fixture.config.paths.db_dir).unwrap().count();
    let before_count = db_files();
    let original = fs::metadata(&path).unwrap().permissions();
    let mut ro = original.clone();
    ro.set_readonly(true);
    fs::set_permissions(&path, ro).unwrap();
    let isolated = search::execute(&fixture.config, &query);
    fs::set_permissions(&path, original).unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(db_files(), before_count);
    let isolated = isolated.unwrap();
    assert_eq!(isolated["total"], 0);
    assert_eq!(isolated["index_rebuilt"], true);
    // 回滚日志模式下，另一个读者不阻止 BEGIN IMMEDIATE，却会阻止 COMMIT。
    let reader = fixture.index();
    reader
        .execute_batch("PRAGMA journal_mode=DELETE; BEGIN; SELECT count(*) FROM fragments;")
        .unwrap();
    let deferred = search::execute(&fixture.config, &query);
    reader.execute_batch("ROLLBACK").unwrap();
    assert_eq!(deferred.unwrap()["total"], 0);
    assert_eq!(fs::read(&path).unwrap(), before);
    let repaired = fixture.execute(&query);
    assert_eq!(repaired["total"], 0);
    assert_eq!(repaired["index_rebuilt"], true);
    // 旧程序强制重建会重建表，但不会删除未知元数据。同一源库修订不能复用旧证明。
    let checked = fixture.meta()["context_ranges_revision"].clone();
    let index = fixture.index();
    index
        .execute_batch("CREATE TABLE rebuilding(x); DROP TABLE rebuilding;")
        .unwrap();
    write_bad_location(&index);
    index
        .execute(
            "INSERT OR REPLACE INTO index_meta VALUES('context_ranges_revision',?)",
            [&checked],
        )
        .unwrap();
    drop(index);
    assert_eq!(fixture.execute(&query)["index_rebuilt"], true);
    assert_ne!(fixture.meta()["context_ranges_revision"], checked);
    // 旧程序增量切库再切回时，表结构和源修订都可能恢复到原值。
    let index = fixture.index();
    write_bad_location(&index);
    drop(index);
    assert!(!fixture.meta().contains_key("context_ranges_revision"));
    assert_eq!(fixture.execute(&query)["index_rebuilt"], true);
    // 同名空触发器不能为新建索引的校验记录提供保护。
    fixture
        .index()
        .execute_batch(
            "DROP TRIGGER invalidate_context_ranges;
         CREATE TRIGGER invalidate_context_ranges AFTER DELETE ON index_meta BEGIN SELECT 1; END;",
        )
        .unwrap();
    fixture.execute(&reindex());
    write_bad_location(&fixture.index());
    assert!(!fixture.meta().contains_key("context_ranges_revision"));
    assert_eq!(fixture.execute(&query)["index_rebuilt"], true);
    query.phrase = true;
    let warm = fixture.execute(&query);
    assert_eq!(warm["source_rows_read"], 0);
    assert_eq!(warm["total"], 0);
    query.source = Some("S001".into());
    assert_eq!(fixture.execute(&query)["total"], 1);
}

#[test]
fn legacy_user_section_does_not_start_a_context_sequence_without_a_source_anchor() {
    use ai_daily_report::{
        reports::{data::ReportSource, personal::EvidenceAttachment},
        snapshots::digest,
    };
    let fixture = Fixture::new();
    let (mut report, _) = attachment_report("原表");
    let note = "无锚点的历史补充";
    report.user_notes = note.into();
    let mut user = ReportSource::user(note, chrono::Utc::now());
    user.coverage_limits["personal"] = json!({"context":[{"text":note,"ranges":[]}]});
    report.sources.push(user);
    let markdown = format!("## 用户补充原文\n表头、标题或单位\n<a id=\"s002-p1\"></a>\n<pre><code>{note}</code></pre>\n");
    report.evidence_attachment = Some(EvidenceAttachment {
        sha256: digest(markdown.as_bytes()),
        markdown,
    });
    report.validate().unwrap();
    fixture.put("daily", &report.date, json!(report));
    let hits = fixture.execute(&arguments(note));
    let location = hits["results"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|hit| hit.get("location"))
        .unwrap();
    assert_eq!(location["source_id"], "user_input");
    assert!(location["source_ranges"].is_null(), "{hits}");
}

#[test]
fn legacy_attachment_still_requires_both_unit_and_quote_fingerprint() {
    use ai_daily_report::{reports::personal::SCAN_TEMPLATE, snapshots::digest};
    let fixture = Fixture::new();
    let quote = "旧版单元摘要";
    let (mut report, _) = attachment_report(quote);
    let original = report.render_attachment(SCAN_TEMPLATE).unwrap().unwrap();
    for marker in ["sample-12".into(), digest(quote.as_bytes())] {
        let mut changed = original.clone();
        assert!(changed.markdown.contains(&marker));
        changed.markdown = changed.markdown.replace(&marker, "错位");
        changed.sha256 = digest(changed.markdown.as_bytes());
        report.evidence_attachment = Some(changed);
        fixture.put("daily", &report.date, json!(report));
        let hits = fixture.execute(&arguments(quote));
        assert_eq!(hits["total"], 1);
        let loc = &hits["results"][0]["location"];
        assert!(loc["source_ranges"].is_null());
        assert!(loc["range"].as_str().unwrap().contains("汇总"));
    }
}

#[test]
fn user_caption_and_code_like_lines_in_the_note_keep_the_user_source() {
    use ai_daily_report::reports::{data::ReportSource, personal::DETAILED_SCAN_TEMPLATE};
    let fixture = Fixture::new();
    let (mut report, _) = attachment_report("表格里的原文");
    let note = "个人备注\n变更后 · 假标题\n[查看相同原文](#s001-p1)\n补充说明定位";
    report.schema_version = 6;
    report.user_notes = note.into();
    report
        .sources
        .push(ReportSource::user(note, chrono::Utc::now()));
    report.evidence_attachment = report.render_attachment(DETAILED_SCAN_TEMPLATE).unwrap();
    let markdown = &report.evidence_attachment.as_ref().unwrap().markdown;
    assert!(markdown.lines().any(|l| l == "用户陈述"));
    fixture.put("daily", &report.date, json!(report));
    let mut args = arguments("补充说明定位");
    args.source = Some("S002".into());
    let hits = fixture.execute(&args);
    // User notes are searchable both as a report field and as published material.
    assert_eq!(hits["total"], 2);
    let locations: Vec<_> = hits["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|hit| hit.get("location"))
        .collect();
    let [loc] = locations.as_slice() else {
        panic!("{hits}")
    };
    assert_eq!(loc["anchor"], "s002-p1");
    assert_eq!(loc["source_id"], "user_input");
    assert!(loc["source_ranges"].is_null());
    assert!(loc["original_link"].is_null());
}

#[test]
fn attachment_notes_end_source_scope_and_unpositioned_quotes_keep_their_anchor() {
    use ai_daily_report::{reports::personal::EvidenceAttachment, snapshots::digest};
    let fixture = Fixture::new();
    let quote = "附件无页码示例";
    let (mut report, _) = attachment_report(quote);
    report.schema_version = 6;
    report.evidence.values_mut().next().unwrap()[0]
        .ranges
        .clear();
    for note in ["附件因字节上限省略了 2 块补充材料", "省略补充材料 2 块"] {
        let markdown = format!(
            "<a id=\"s001\"></a>\n本次读取\n\n<a id=\"s001-p1\"></a>\n<pre><code>{quote}</code></pre>\n\n{note}，范围核对说明。\n"
        );
        report.evidence_attachment = Some(EvidenceAttachment {
            sha256: digest(markdown.as_bytes()),
            markdown,
        });
        fixture.put("daily", &report.date, json!(report));
        let mut args = arguments(quote);
        args.source = Some("S001".into());
        let hits = fixture.execute(&args);
        assert_eq!(hits["total"], 1);
        let loc = &hits["results"][0]["location"];
        assert_eq!(loc["anchor"], "s001-p1");
        assert_eq!(loc["source_ranges"], json!([]));
        assert_eq!(loc["line_end"], 5);
        let args = arguments("范围核对说明");
        let notes = fixture.execute(&args);
        assert_eq!(notes["total"], 1);
        assert_eq!(notes["results"][0]["sources"], json!([]));
    }
}

#[test]
fn only_published_attachment_text_is_searchable_with_its_path_anchor_and_range() {
    use ai_daily_report::{
        reports::personal::{DETAILED_SCAN_TEMPLATE, SCAN_TEMPLATE},
        snapshots::digest,
    };
    let fixture = Fixture::new();
    let quote = format!("{}<凭据>_尾部核差\n合成附注", "前置资料".repeat(1100));
    let (mut report, range) = attachment_report(&quote);
    let mut args = arguments("<凭据>_尾部核差");
    args.source = Some("s001".into());
    for (version, template, id) in [
        (5, SCAN_TEMPLATE, "s001"),
        (6, DETAILED_SCAN_TEMPLATE, "s001-p1"),
    ] {
        report.schema_version = version;
        report.evidence_attachment = None;
        report.evidence_attachment = report.render_attachment(template).unwrap();
        let attachment = report.evidence_attachment.as_ref().unwrap();
        fixture.put("daily", &report.date, json!(report));
        let result = fixture.execute(&args);
        assert_eq!(result["total"], 1, "v{version}");
        let hit = &result["results"][0];
        assert_eq!(hit["sources"], json!(["S001"]));
        let loc = &hit["location"];
        assert_eq!(loc["relative_path"], "样本/合成表.xlsx");
        assert_eq!(loc["source_ranges"], json!([range]));
        assert!(loc["range"].as_str().unwrap().contains("汇总"));
        assert_eq!(
            loc["link"],
            format!("{}#{id}", attachment.link(&report.date))
        );
        let start = loc["line_start"].as_u64().unwrap() as usize;
        let end = loc["line_end"].as_u64().unwrap() as usize;
        assert!(attachment
            .markdown
            .lines()
            .skip(start - 1)
            .take(end - start + 1)
            .any(|line| line.contains("尾部核差")));
        assert!(search::render(&result, Format::Text).contains(loc["link"].as_str().unwrap()));
    }
    let mut repeated = report.clone();
    let mut second = repeated.sources[0].clone();
    let mut second_refs = repeated.evidence[&second.source_id].clone();
    second.source_id = format!("src_{}", digest(b"second-test-block"));
    second_refs[0].source_id.clone_from(&second.source_id);
    second_refs[0].ranges[0].start = 22;
    second_refs[0].ranges[0].end = 24;
    repeated
        .evidence
        .insert(second.source_id.clone(), second_refs);
    repeated.sources.push(second);
    repeated.evidence_attachment = None;
    repeated
        .render_detailed_output(DETAILED_SCAN_TEMPLATE)
        .unwrap();
    fixture.put("daily", &repeated.date, json!(repeated));
    let mut alias_args = arguments("尾部核差");
    alias_args.source = Some("S002".into());
    let result = fixture.execute(&alias_args);
    assert_eq!(result["total"], 1);
    let alias = &result["results"][0]["location"];
    assert_eq!(alias["anchor"], "s002");
    assert_eq!(alias["source_ranges"][0]["start"], 22);
    assert!(alias["original_link"]
        .as_str()
        .unwrap()
        .ends_with("#s001-p1"));

    // A frozen custom attachment omitted the source but the validated quote still exists
    // in report.evidence. Only the bytes actually published under this new hash may match.
    let attachment = report.evidence_attachment.as_mut().unwrap();
    attachment.markdown = "冻结的独立说明\n另附定位文字\n".into();
    attachment.sha256 = digest(attachment.markdown.as_bytes());
    fixture.put("daily", &report.date, json!(report));
    assert_eq!(fixture.execute(&args)["total"], 0);
    let result = fixture.execute(&arguments("定位文字"));
    assert_eq!(result["total"], 1);
    assert_eq!(result["results"][0]["sources"], json!([]));
    assert_eq!(result["results"][0]["location"]["line_end"], 2);
    report
        .evidence_attachment
        .as_mut()
        .unwrap()
        .markdown
        .push('坏');
    fixture.put("daily", &report.date, json!(report));
    assert_eq!(fixture.execute(&arguments("定位文字"))["total"], 0);
}

#[test]
fn bounded_v7_attachment_with_dedup_and_compact_ranges_is_searchable() {
    use ai_daily_report::{reports::personal::EvidenceAttachment, snapshots::digest};
    let fixture = Fixture::new();
    let heading = "共管账户双人复核规则";
    let (mut report, mut first_range) = attachment_report("首块内容行");
    let (mut second_report, mut second_range) = attachment_report("次块内容行");
    report.schema_version = 6;
    first_range.end = first_range.start + 1;
    let mut first_col2 = first_range.clone();
    first_col2.column_start = Some(4);
    first_col2.column_end = Some(6);
    report.sources[0].coverage_limits["personal"] =
        json!({"context":[{"text":heading,"ranges":[first_range.clone(), first_col2.clone()]}]});
    let mut second = second_report.sources.remove(0);
    let mut refs = second_report.evidence.remove(&second.source_id).unwrap();
    second.source_id = format!("src_{}", digest(b"second-v7-heading"));
    refs[0].source_id.clone_from(&second.source_id);
    refs[0].ranges[0].start = 22;
    refs[0].ranges[0].end = 24;
    second_range.start = 20;
    second_range.end = 21;
    let mut second_col2 = second_range.clone();
    second_col2.column_start = Some(4);
    second_col2.column_end = Some(6);
    second.coverage_limits["personal"] =
        json!({"context":[{"text":heading,"ranges":[second_range.clone(), second_col2.clone()]}]});
    report.evidence.insert(second.source_id.clone(), refs);
    report.sources.push(second);
    let markdown = format!(
        "<a id=\"personal-evidence\"></a>\n\
         # {} 个人日报 · 完整依据\n\n\
         ## 材料范围\n\n\
         ## 采纳材料原文\n\n\
         <a id=\"s001\"></a>\n\
         ### S001 · 样本/合成表.xlsx\n\n\
         观察时间 2026-10-10 09:00。\n\
         - 解析或摘录上限导致未覆盖 · 汇总 · 第 50–100 行，第 1–5 列\n\n\
         表头、标题或单位 · 汇总 · 第 12 行，第 2–5 列\n\n\
         <a id=\"s001-p1\"></a>\n\
         <pre><code>{heading}</code></pre>\n\n\
         本次读取 · 汇总 · 第 12–13 行，第 2–3 列\n\n\
         <a id=\"s001-p2\"></a>\n\
         <pre><code>首块内容行</code></pre>\n\n\
         <a id=\"s002\"></a>\n\
         ### S002 · 样本/合成表.xlsx\n\n\
         观察时间 2026-10-10 09:00。\n\n\
         表头、标题或单位 · 汇总 · 第 20 行，第 2–5 列\n\n\
         [查看相同原文](#s001-p1)\n\n\
         本次读取 · 汇总 · 第 22–23 行，第 2–3 列\n\n\
         <a id=\"s002-p2\"></a>\n\
         <pre><code>次块内容行</code></pre>\n",
        report.date
    );
    let compact = "汇总 · 第 20 行，第 2–5 列";
    for (label, matches) in [
        (compact, true),
        (
            "汇总 · 第 20 行，第 2–3 列、汇总 · 第 20 行，第 4–5 列",
            true,
        ),
        ("汇总 · 第 20 行，第 2–6 列", false),
        (
            "汇总 · 第 20 行，第 4–5 列、汇总 · 第 20 行，第 2–3 列",
            false,
        ),
    ] {
        let markdown = markdown.replace(compact, label);
        report.evidence_attachment = Some(EvidenceAttachment {
            sha256: digest(markdown.as_bytes()),
            markdown,
        });
        fixture.put("daily", &report.date, json!(report));
        let output = fixture.cli(&[
            "--query", heading, "--phrase", "--source", "S002", "--format", "json",
        ]);
        assert!(output.status.success());
        let hits: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(hits["total"], usize::from(matches), "{label}");
        if matches {
            let loc = &hits["results"][0]["location"];
            assert_eq!(loc["anchor"], "s002");
            assert_eq!(loc["range"], label);
            assert_eq!(loc["source_ranges"], json!([second_range, second_col2]));
            assert!(loc["original_link"].as_str().unwrap().ends_with("#s001-p1"));
        }
    }
}

#[test]
fn attachment_search_decodes_cr_entities_and_preserves_literal_entity_text() {
    use ai_daily_report::{reports::personal::EvidenceAttachment, snapshots::digest};
    let fixture = Fixture::new();

    // 1) Real \r\n and lone \r in repeated quotes (rendered with `&#13;` by source_verbatim)
    let cr_quote = "回车首行\r\n回车中行\r回车末行";
    let (mut report, _) = attachment_report(cr_quote);
    report.schema_version = 6;
    let mut second = report.sources[0].clone();
    let mut second_refs = report.evidence[&second.source_id].clone();
    second.source_id = format!("src_{}", digest(b"second-cr-quote"));
    second_refs[0].source_id.clone_from(&second.source_id);
    second_refs[0].ranges[0].start = 30;
    second_refs[0].ranges[0].end = 33;
    let second_ranges = second_refs[0].ranges.clone();
    report
        .evidence
        .insert(second.source_id.clone(), second_refs);
    report.sources.push(second);
    let encoded_cr = "回车首行&#13;\n回车中行&#13;回车末行";
    let md_cr = format!(
        "<a id=\"personal-evidence\"></a>\n\
         # {} 个人日报 · 完整依据\n\n\
         <a id=\"s001\"></a>\n\
         ### S001 · 样本/文本.txt\n\n\
         观察时间 2026-10-10 09:00。\n\n\
         本次读取 · 文本 · 第 1–3 行\n\n\
         <a id=\"s001-p1\"></a>\n\
         <pre><code>{encoded_cr}</code></pre>\n\n\
         <a id=\"s002\"></a>\n\
         ### S002 · 样本/文本.txt\n\n\
         观察时间 2026-10-10 09:00。\n\n\
         本次读取 · 文本 · 第 30–32 行\n\n\
         [查看相同原文](#s001-p1)\n",
        report.date
    );
    report.evidence_attachment = Some(EvidenceAttachment {
        sha256: digest(md_cr.as_bytes()),
        markdown: md_cr,
    });
    fixture.put("daily", &report.date, json!(report));

    let hits = fixture.execute(&SearchArgs {
        phrase: true,
        source: Some("S002".into()),
        ..arguments("回车首行\n回车中行\n回车末行")
    });
    assert_eq!(hits["total"], 1);
    let loc = &hits["results"][0]["location"];
    assert_eq!(loc["source_ranges"], json!(second_ranges));
    assert!(loc["original_link"].as_str().unwrap().ends_with("#s001-p1"));
    assert_eq!(fixture.execute(&arguments("&#13;"))["total"], 0);

    // 2) Literal `&#13;` in source text (rendered as `&amp;#13;` by source_verbatim)
    let literal_fixture = Fixture::new();
    let (mut literal_report, literal_range) = attachment_report("字面符号 &#13; 保留原文");
    literal_report.schema_version = 6;
    let md_literal = format!(
        "<a id=\"personal-evidence\"></a>\n\
         # {} 个人日报 · 完整依据\n\n\
         <a id=\"s001\"></a>\n\
         ### S001 · 样本/转义.txt\n\n\
         观察时间 2026-10-10 09:00。\n\n\
         本次读取 · 转义 · 第 1 行\n\n\
         <a id=\"s001-p1\"></a>\n\
         <pre><code>字面符号 &amp;#13; 保留原文</code></pre>\n",
        literal_report.date
    );
    literal_report.evidence_attachment = Some(EvidenceAttachment {
        sha256: digest(md_literal.as_bytes()),
        markdown: md_literal,
    });
    literal_fixture.put("daily", &literal_report.date, json!(literal_report));
    let lit_hits = literal_fixture.execute(&SearchArgs {
        phrase: true,
        ..arguments("字面符号 &#13; 保留原文")
    });
    assert_eq!(lit_hits["total"], 1);
    assert_eq!(
        lit_hits["results"][0]["location"]["source_ranges"],
        json!([literal_range])
    );
}
