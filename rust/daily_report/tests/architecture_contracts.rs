use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::Command,
    sync::OnceLock,
};

#[path = "architecture_contracts/complexity.rs"]
mod complexity;
#[path = "architecture_contracts/macro_args.rs"]
mod macro_args;
#[path = "architecture_contracts/regressions.rs"]
mod regressions;
#[path = "architecture_contracts/source.rs"]
mod source;
#[path = "architecture_contracts/sql.rs"]
mod sql;

use source::{build_crate_graph, CrateGraph, Edges};
use sql::{has_phase_set, writes_indexed_reports};

const ROOT: &str = "<crate root>";
const APPROVED_ROOTS: [&str; 4] = [
    "daily_report/src/lib.rs",
    "daily_report/src/main.rs",
    "daily_parsers/src/lib.rs",
    "pdf_worker/src/main.rs",
];

fn workspace_graphs() -> &'static BTreeMap<String, CrateGraph> {
    static GRAPHS: OnceLock<BTreeMap<String, CrateGraph>> = OnceLock::new();
    GRAPHS.get_or_init(|| product_graphs(cargo_metadata()))
}

fn product_graphs(metadata: &serde_json::Value) -> BTreeMap<String, CrateGraph> {
    let rust_dir = Path::new(metadata["workspace_root"].as_str().unwrap());
    cargo_product_targets(metadata)
        .into_iter()
        .map(|(root, binary)| {
            let graph = build_crate_graph(&rust_dir.join(&root), binary);
            (root, graph)
        })
        .collect()
}

struct Tarjan<'a> {
    edges: &'a Edges,
    index: usize,
    indices: BTreeMap<String, usize>,
    lowlink: BTreeMap<String, usize>,
    stack: Vec<String>,
    on_stack: BTreeSet<String>,
    sccs: Vec<Vec<String>>,
}

impl<'a> Tarjan<'a> {
    fn find_cycles(edges: &'a Edges) -> Vec<Vec<String>> {
        let mut solver = Self {
            edges,
            index: 0,
            indices: BTreeMap::new(),
            lowlink: BTreeMap::new(),
            stack: Vec::new(),
            on_stack: BTreeSet::new(),
            sccs: Vec::new(),
        };
        for node in edges.keys() {
            if !solver.indices.contains_key(node) {
                solver.strong_connect(node);
            }
        }
        solver.sccs.into_iter().filter(|c| c.len() > 1).collect()
    }

    fn strong_connect(&mut self, v: &str) {
        let v_idx = self.index;
        self.index += 1;
        self.indices.insert(v.to_owned(), v_idx);
        self.lowlink.insert(v.to_owned(), v_idx);
        self.stack.push(v.to_owned());
        self.on_stack.insert(v.to_owned());

        if let Some(neighbors) = self.edges.get(v) {
            for w in neighbors.keys() {
                if !self.indices.contains_key(w) {
                    self.strong_connect(w);
                    let low_w = self.lowlink[w];
                    let low_v = self.lowlink.get_mut(v).unwrap();
                    *low_v = (*low_v).min(low_w);
                } else if self.on_stack.contains(w) {
                    let idx_w = self.indices[w];
                    let low_v = self.lowlink.get_mut(v).unwrap();
                    *low_v = (*low_v).min(idx_w);
                }
            }
        }

        if self.lowlink[v] == v_idx {
            let mut component = Vec::new();
            while let Some(w) = self.stack.pop() {
                self.on_stack.remove(&w);
                let done = w == v;
                component.push(w);
                if done {
                    break;
                }
            }
            component.sort();
            self.sccs.push(component);
        }
    }
}

#[test]
fn workspace_has_zero_module_cycles() {
    let mut violations = Vec::new();
    for (root, graph) in workspace_graphs() {
        // Visible with --show-output so the architecture map can be read from this same check.
        for (owner, local) in &graph.edges {
            let targets: Vec<_> = local
                .keys()
                .chain(
                    graph
                        .workspace_edges
                        .get(owner)
                        .into_iter()
                        .flat_map(|edges| edges.keys()),
                )
                .cloned()
                .collect();
            println!("{root} | {owner} -> {}", targets.join(", "));
        }
        violations.extend(cycle_diagnostics(root, &graph.edges));
    }
    assert!(
        violations.is_empty(),
        "module dependency cycles:\n{}",
        violations.join("\n")
    );
}

fn cycle_diagnostics(root: &str, graph: &Edges) -> Vec<String> {
    Tarjan::find_cycles(graph)
        .into_iter()
        .map(|component| {
            let mut edges = Vec::new();
            for module in &component {
                for (target, location) in &graph[module] {
                    if component.contains(target) {
                        edges.push(format!("  {module} -> {target} ({location})"));
                    }
                }
            }
            format!("{root} {component:?}\n{}", edges.join("\n"))
        })
        .collect()
}

#[test]
fn workspace_has_zero_submodule_cycles() {
    let mut violations = Vec::new();
    for (root, graph) in workspace_graphs() {
        println!(
            "{root}: {} module and root-definition nodes",
            graph.submodule_edges.len()
        );
        // One JSON record per Cargo target. Each edge keeps its source location.
        println!(
            "{}",
            serde_json::json!({
                "target": root,
                "module_dependencies": graph.submodule_edges,
                "workspace_imports_by_top_level": graph.workspace_edges,
            })
        );
        violations.extend(cycle_diagnostics(root, &graph.submodule_edges));
    }
    assert!(
        violations.is_empty(),
        "submodule dependency cycles:\n{}",
        violations.join("\n")
    );
}

// Layer direction comes from docs/architecture/deentropy-map.md, section 2.3.
fn documented_layers(root: &str) -> &'static [&'static [&'static str]] {
    match root {
        "daily_report/src/lib.rs" => &[
            &["types", "infra"],
            &["snapshots", "scan", "processing_cache"],
            &["config", "reports", "evidence"],
            &["store", "model", "publish"],
            &[
                "run",
                "operations",
                "health",
                "maintenance",
                "search",
                "personal_recovery",
            ],
            &["cli", ROOT],
        ],
        "daily_report/src/main.rs" => &[&[], &[], &[], &[], &[], &[ROOT]],
        "daily_parsers/src/lib.rs" => &[
            &["settings", "discovery"],
            &["contract"],
            &["office", "text", "pdf_wire"],
            &[ROOT],
        ],
        "pdf_worker/src/main.rs" => &[&["error", "excerpt", "ocr", "source"], &["reader"], &[ROOT]],
        _ => panic!("missing layer map for {root}"),
    }
}

fn module_layer(layers: &[&[&str]], module: &str) -> Option<usize> {
    let mut matches = layers
        .iter()
        .enumerate()
        .filter_map(|(layer, names)| names.contains(&module).then_some(layer));
    let layer = matches.next();
    assert!(
        matches.next().is_none(),
        "module {module} has multiple layers"
    );
    layer
}

fn graph_layer(graph: &CrateGraph, layers: &[&[&str]], owner: &str) -> Option<usize> {
    module_layer(layers, owner).or_else(|| {
        if !owner.starts_with("crate::") {
            return None;
        }
        if graph.binary_entry {
            module_layer(layers, ROOT)
        } else {
            Some(0) // Library root definitions are shared primitives. ROOT is the facade.
        }
    })
}

fn check_direction(
    violations: &mut Vec<String>,
    owner: &str,
    owner_layer: usize,
    target: &str,
    target_layer: usize,
    location: &str,
) {
    // The cycle gate checks peers. Existing same-layer edges include types -> infra and main -> cli.
    if target_layer > owner_layer {
        violations.push(format!(
            "{owner} (L{owner_layer}) -> {target} (L{target_layer}) ({location})"
        ));
    }
}

fn layer_violations(graph: &CrateGraph, layers: &[&[&str]]) -> Vec<String> {
    let mut violations = Vec::new();
    for (owner, edges) in &graph.edges {
        let Some(owner_layer) = graph_layer(graph, layers, owner) else {
            violations.push(format!("module {owner} has no layer assignment"));
            continue;
        };
        for (target, location) in edges {
            if let Some(target_layer) = graph_layer(graph, layers, target) {
                check_direction(
                    &mut violations,
                    owner,
                    owner_layer,
                    target,
                    target_layer,
                    location,
                );
            }
        }
    }
    violations
}

fn workspace_dependency_violations(root: &str, graph: &CrateGraph) -> Vec<String> {
    let allowed: &[&str] = match root {
        "daily_report/src/main.rs" => &["ai_daily_report", "daily_parsers"],
        "daily_report/src/lib.rs" | "pdf_worker/src/main.rs" => &["daily_parsers"],
        "daily_parsers/src/lib.rs" => &[],
        _ => panic!("missing workspace dependency policy for {root}"),
    };
    let mut violations = Vec::new();
    for (owner, imports) in &graph.workspace_edges {
        for (target, location) in imports {
            let package = target.split("::").next().unwrap();
            if !allowed.contains(&package) {
                violations.push(format!(
                    "{root}: {owner} -> {target} (disallowed workspace dependency, {location})"
                ));
            }
        }
    }
    violations
}

fn workspace_layer_violations(graphs: &BTreeMap<String, CrateGraph>) -> Vec<String> {
    let mut violations = Vec::new();
    for (root, graph) in graphs {
        violations.extend(
            layer_violations(graph, documented_layers(root))
                .into_iter()
                .map(|edge| format!("{root}: {edge}")),
        );
        violations.extend(workspace_dependency_violations(root, graph));
    }

    // The architecture map also calls out retention's dependency on the run orchestrator.
    if let Some(location) = graphs["daily_report/src/lib.rs"]
        .edges
        .get("maintenance")
        .and_then(|edges| edges.get("run"))
    {
        violations.push(format!(
            "daily_report/src/lib.rs: maintenance -> run (disallowed same-layer dependency, {location})"
        ));
    }

    // Cargo builds main and lib as separate crates in the same six-layer application.
    let main = "daily_report/src/main.rs";
    let library = "daily_report/src/lib.rs";
    let main_graph = &graphs[main];
    let library_graph = &graphs[library];
    for (owner, imports) in &main_graph.workspace_edges {
        let Some(owner_layer) = graph_layer(main_graph, documented_layers(main), owner) else {
            continue; // Reported by the coverage check above.
        };
        for (target, location) in imports {
            let Some(symbol) = target.strip_prefix("ai_daily_report::") else {
                continue;
            };
            let target_owner = library_graph
                .root_definitions
                .get(symbol)
                .map_or(symbol, String::as_str);
            if let Some(target_layer) =
                graph_layer(library_graph, documented_layers(library), target_owner)
            {
                check_direction(
                    &mut violations,
                    &format!("{main}: {owner}"),
                    owner_layer,
                    target,
                    target_layer,
                    location,
                );
            }
        }
    }

    violations
}

#[test]
fn workspace_modules_follow_documented_layers() {
    let violations = workspace_layer_violations(workspace_graphs());
    assert!(
        violations.is_empty(),
        "documented module layer violations:\n{}",
        violations.join("\n")
    );
}

fn forbidden_dependencies(graph: &CrateGraph, module: &str, allowed: &[&str]) -> Vec<String> {
    graph.edges[module]
        .iter()
        .filter(|(target, _)| !allowed.contains(&target.as_str()))
        .map(|(target, location)| format!("{module} -> {target} ({location})"))
        .collect()
}

#[test]
fn daily_report_and_parsers_layer_boundaries() {
    let graphs = workspace_graphs();
    let daily_report = &graphs["daily_report/src/lib.rs"];
    let daily_parsers = &graphs["daily_parsers/src/lib.rs"];
    let mut violations = Vec::new();
    const REPORT_ERROR: &str = "crate::ReportError";
    for (module, allowed) in [
        ("infra", &[REPORT_ERROR][..]),
        ("types", &["infra", REPORT_ERROR][..]),
        ("processing_cache", &["infra", "types", REPORT_ERROR][..]),
        ("scan", &["infra", "types", REPORT_ERROR][..]),
        ("reports", &["infra", "types", REPORT_ERROR][..]),
        (
            "snapshots",
            &["infra", "processing_cache", "types", REPORT_ERROR][..],
        ),
    ] {
        violations.extend(
            forbidden_dependencies(daily_report, module, allowed)
                .into_iter()
                .map(|edge| format!("daily_report::{edge}")),
        );
    }
    if let Some(location) = daily_report.edges["publish"].get("processing_cache") {
        violations.push(format!(
            "daily_report::publish -> processing_cache ({location})"
        ));
    }
    if let Some(location) = daily_parsers.edges["settings"].get("contract") {
        violations.push(format!("daily_parsers::settings -> contract ({location})"));
    }
    assert!(
        violations.is_empty(),
        "module layer boundary violations:\n{}",
        violations.join("\n")
    );
}

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
}

struct ProductionFile {
    lines: usize,
    tokens: source::ProductionTokens,
}

fn production_sources() -> &'static BTreeMap<String, ProductionFile> {
    static FILES: OnceLock<BTreeMap<String, ProductionFile>> = OnceLock::new();
    FILES.get_or_init(|| {
        let rust = repo_root().join("rust").canonicalize().unwrap();
        let mut files = BTreeMap::new();
        for (root, graph) in workspace_graphs() {
            let src = rust.join(Path::new(root).parent().unwrap());
            for (rel, production) in &graph.non_test_files {
                let path = src.join(rel).canonicalize().unwrap();
                let relative = path
                    .strip_prefix(&rust)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .replace('\\', "/");
                let file = files.entry(relative).or_insert_with(|| ProductionFile {
                    lines: production.lines().count(),
                    tokens: source::ProductionTokens::parse(production),
                });
                file.tokens
                    .field_accesses
                    .extend(graph.field_accesses[rel].iter().cloned());
                if let Some(paths) = graph.aliased_paths.get(rel) {
                    file.tokens.associated_paths.extend(paths.iter().cloned());
                }
            }
        }
        files
    })
}

fn production_owners(
    scope: &str,
    matches: impl Fn(&source::ProductionTokens) -> bool,
) -> Vec<&'static str> {
    production_sources()
        .iter()
        .filter_map(|(path, file)| {
            let relative = path.strip_prefix(scope)?;
            matches(&file.tokens).then_some(relative)
        })
        .collect()
}

fn assert_owners(
    label: &str,
    scope: &str,
    allowed: &[&str],
    matches: impl Fn(&source::ProductionTokens) -> bool,
) {
    let owners = production_owners(scope, matches);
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
fn daily_entry_points_share_one_function_item() {
    use ai_daily_report::{
        run,
        types::{ReportOutcome, ReportRequest},
        ReportError,
    };
    fn same_entry<Entry>(_: Entry, _: Entry) {}
    let _: fn(ReportRequest, &run::App) -> Result<ReportOutcome, ReportError> = run::run_report;
    same_entry(run::run_report, run::run_daily);
    same_entry(run::run_report, run::personal::run_daily);
}

#[test]
fn single_source_of_truth_invariants() {
    let report = "daily_report/src/";
    // SQL 字符串、测试固件和仅使用单列的过期检查不构成快照引用。
    assert_owners("run snapshot column pair", report, &["store/*"], |tokens| {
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
        assert_owners(kind, report, &["snapshots.rs"], |tokens| {
            tokens.strings.contains(kind) || tokens.strings.contains(&prefix)
        });
    }
    // 历史模板保留原样。Rust 发布及检索必须共用解析标题、链接和截断说明的词表。
    for label in [
        "本次读取",
        "变更前",
        "变更后",
        "表头、标题或单位",
        "用户陈述",
    ] {
        assert_owners(label, report, &["reports/personal/material.rs"], |tokens| {
            tokens.strings.contains(label)
        });
    }
    for prefix in ["[查看相同原文](#", "附件因字节上限省略了", "省略补充材料 "]
    {
        assert_owners(
            prefix,
            report,
            &["reports/personal/material.rs"],
            |tokens| {
                tokens
                    .strings
                    .iter()
                    .any(|literal| literal.contains(prefix))
            },
        );
    }
    assert_owners(
        "PDFium companion filename",
        "",
        &["daily_parsers/src/pdf_wire.rs"],
        |tokens| tokens.strings.contains("pdfium.dll"),
    );
    assert_owners("usable excerpt label", report, &["types.rs"], |tokens| {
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
    assert_owners("user source ID", report, &["reports/data.rs"], |tokens| {
        tokens.strings.contains("user_input")
    });
    assert_owners("file source ID prefix", report, &["types.rs"], |tokens| {
        tokens
            .strings
            .iter()
            .any(|value| value == "src_" || value.starts_with("src_{"))
    });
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
        assert_owners(label, report, &["scan/mod.rs"], |tokens| {
            tokens.strings.contains(label)
        });
    }
    // 扫描原因和省略分类恰有两个同名值，各自保留自己的持久化契约。
    for label in ["file_size_policy", "office_content_missing"] {
        assert_eq!(
            production_owners(report, |tokens| tokens.strings.contains(label)),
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
        assert_owners(label, report, &["reports/personal/types.rs"], |tokens| {
            tokens.strings.contains(label)
        });
    }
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
    assert_owners(
        "indexed report writes",
        report,
        &["search/storage.rs"],
        |tokens| tokens.strings.iter().any(|sql| writes_indexed_reports(sql)),
    );
    for marker in ["index_meta", "checked_revision", "source_revision"] {
        assert_owners(
            marker,
            "daily_report/src/search",
            &["/storage.rs"],
            |tokens| tokens.strings.iter().any(|s| s.contains(marker)),
        );
    }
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
        assert_owners(marker, report, &["lib.rs"], |tokens| {
            tokens.strings.contains(marker)
        });
    }
    assert_owners(
        "CLI and scheduled error fields",
        report,
        &["lib.rs"],
        |tokens| {
            tokens
                .object_keys
                .iter()
                .any(|keys| keys.contains("retryable") && keys.contains("error_code"))
        },
    );
    for phases in [
        &["'generating'", "'prepared'"][..],
        &["'db_committed'", "'generating'", "'prepared'"][..],
    ] {
        assert_owners(&phases.join(","), report, &["store/queries.rs"], |tokens| {
            tokens.strings.iter().any(|sql| has_phase_set(sql, phases))
        });
    }
    for marker in ["coverage_publish:%", "model_check_success_v1:"] {
        assert_owners(marker, report, &["store/queries.rs"], |tokens| {
            tokens.strings.iter().any(|s| s.contains(marker))
        });
    }
    for marker in ["personal_work", "Asia/Shanghai"] {
        let quoted = format!("'{marker}'");
        assert_owners(marker, report, &["types.rs"], |tokens| {
            tokens.strings.contains(marker) || tokens.strings.iter().any(|s| s.contains(&quoted))
        });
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
    for marker in ["127.0.0.1:3425", "codex/", "bochu/deepseek"] {
        assert_owners(marker, report, &["config/*"], |tokens| {
            tokens
                .strings
                .iter()
                .any(|literal| literal.contains(marker))
        });
    }
    assert_owners(
        "interrupted call transition",
        report,
        &["store/calls.rs"],
        |tokens| {
            tokens.strings.iter().any(|literal| {
                literal == "CALL_RESULT_UNKNOWN" || literal.contains("'CALL_RESULT_UNKNOWN'")
            })
        },
    );
    assert_owners("FixedOffset::east_opt", report, &["types.rs"], |tokens| {
        tokens.uses_member("FixedOffset::east_opt", &["chrono"])
    });
    assert_owners("personal report profile", report, &["config/*"], |tokens| {
        tokens.uses_member(
            "ReportProfile::Personal",
            &["crate::config", "ai_daily_report::config"],
        )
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
    for filename in [
        "reports.sqlite3",
        "report_search.sqlite3",
        "scan_cache_v4.sqlite3",
    ] {
        assert_owners(filename, report, &["types.rs"], |tokens| {
            tokens.strings.contains(filename)
        });
    }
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
    for (marker, owner) in [
        ("HEALTH_DB_MISSING", "infra/sqlite.rs"),
        ("DATABASE_MISSING", "store/queries.rs"),
        ("DATABASE_PATH_REDIRECTED", "store/queries.rs"),
    ] {
        assert_owners(marker, report, &[owner], |tokens| {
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
        assert_owners(call, report, owners, |tokens| {
            tokens.uses_member(call, &["rusqlite"])
        });
    }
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

fn cargo_metadata() -> &'static serde_json::Value {
    static METADATA: OnceLock<serde_json::Value> = OnceLock::new();
    METADATA.get_or_init(|| read_cargo_metadata(&repo_root().join("rust")))
}

fn read_cargo_metadata(workspace: &Path) -> serde_json::Value {
    let output = Command::new(env!("CARGO"))
        .current_dir(workspace)
        .args([
            "metadata",
            "--manifest-path",
            "Cargo.toml",
            "--format-version",
            "1",
            "--no-deps",
            "--locked",
            "--offline",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn cargo_product_targets(metadata: &serde_json::Value) -> Vec<(String, bool)> {
    let workspace = Path::new(metadata["workspace_root"].as_str().unwrap());
    let mut compiled = Vec::new();
    for package in metadata["packages"].as_array().unwrap() {
        for target in package["targets"].as_array().unwrap() {
            let kinds = target["kind"].as_array().unwrap();
            if kinds.iter().any(|kind| {
                matches!(
                    kind.as_str(),
                    Some("test" | "bench" | "example" | "custom-build")
                )
            }) {
                continue;
            }
            let source = Path::new(target["src_path"].as_str().unwrap());
            let relative = source
                .strip_prefix(workspace)
                .expect("product target source must be inside the workspace")
                .to_str()
                .unwrap()
                .replace('\\', "/");
            compiled.push((relative, kinds.iter().any(|kind| kind == "bin")));
        }
    }
    compiled
}

#[test]
fn architecture_checks_cover_cargo_production_targets() {
    let mut compiled: Vec<_> = cargo_product_targets(cargo_metadata())
        .into_iter()
        .map(|(root, _)| root)
        .collect();
    compiled.sort();
    let mut checked = APPROVED_ROOTS;
    checked.sort();
    assert_eq!(
        compiled, checked,
        "each Cargo product target needs an architecture policy"
    );
}

#[test]
fn parser_identity_exclusions_match_standalone_tests_and_skip_no_product_source() {
    let rust = repo_root().join("rust").canonicalize().unwrap();
    let inputs: serde_json::Value =
        serde_json::from_slice(&fs::read(rust.join("parser-inputs.json")).unwrap()).unwrap();
    let sources = inputs["sources"].as_array().unwrap();
    let is_input = |name: &Path| {
        sources
            .iter()
            .any(|source| name.starts_with(source.as_str().unwrap()))
    };
    // 构建按原始文件字节计算身份。内联用例即使只改注释，也会使解析缓存失效。
    let inline: Vec<_> = workspace_graphs()
        .values()
        .flat_map(|graph| &graph.inline_test_parents)
        .map(|path| {
            path.canonicalize()
                .unwrap()
                .strip_prefix(&rust)
                .unwrap()
                .to_owned()
        })
        .filter(|name| is_input(name))
        .collect();
    assert!(
        inline.is_empty(),
        "move inline parser tests to tests.rs: {inline:#?}"
    );

    let mut expected = BTreeSet::new();
    for path in workspace_graphs()
        .values()
        .flat_map(|graph| &graph.standalone_tests)
    {
        let file = path.canonicalize().unwrap();
        let name = file
            .strip_prefix(&rust)
            .expect("test module outside Rust workspace");
        if is_input(name) {
            let relative = name.to_str().unwrap().replace('\\', "/");
            assert!(
                !production_sources().contains_key(&relative),
                "production module in parser exclusions: {relative}"
            );
            expected.insert(relative);
        }
    }
    let mut actual: Vec<String> = serde_json::from_value(inputs["excluded_files"].clone()).unwrap();
    actual.sort();
    assert_eq!(
        actual,
        expected.into_iter().collect::<Vec<_>>(),
        "review parser-inputs.json exclusions"
    );
}

#[test]
fn build_inputs_matches_cargo_manifests() {
    let rust = repo_root().join("rust");
    let inputs: serde_json::Value =
        serde_json::from_slice(&fs::read(rust.join("build-inputs.json")).unwrap()).unwrap();
    let packages = cargo_metadata()["packages"].as_array().unwrap();
    let declared: Vec<_> = packages
        .iter()
        .flat_map(|package| package["dependencies"].as_array().unwrap())
        .collect();
    let selected = inputs["selected_dependencies"].as_array().unwrap();
    assert!(!selected.is_empty());
    let mut names = BTreeSet::new();
    for dependency in selected {
        let name = dependency["name"].as_str().unwrap();
        let pin = format!("={}", dependency["version"].as_str().unwrap());
        assert!(names.insert(name), "duplicate selected dependency {name}");
        let requirements: BTreeSet<_> = declared
            .iter()
            .filter(|dep| dep["name"] == name)
            .map(|dep| dep["req"].as_str().unwrap())
            .collect();
        assert_eq!(
            requirements,
            BTreeSet::from([pin.as_str()]),
            "Cargo pins for {name}"
        );
    }
    let worker = packages.iter().find(|p| p["name"] == "pdf_worker").unwrap();
    let pdfium = worker["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dep| dep["name"] == "pdfium-render")
        .unwrap();
    assert_eq!(
        pdfium["uses_default_features"], false,
        "PDFium must select its binding explicitly"
    );
    let features: Vec<_> = pdfium["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|feature| feature.as_str().unwrap())
        .filter(|feature| feature.starts_with("pdfium_"))
        .collect();
    assert_eq!(
        features,
        [inputs["pdfium"]["binding_feature"].as_str().unwrap()],
        "PDFium binding feature"
    );
}

fn release_template_names(repo: &Path) -> Vec<String> {
    // Read the actual manifest value on the supported release platform. Sourcing
    // this file only defines the release lists and functions.
    if cfg!(windows) {
        let output = Command::new("powershell.exe")
            .current_dir(repo)
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command",
                "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); . ./scripts/release_common.ps1; ConvertTo-Json -Compress -InputObject @($ReleaseTemplates)"])
            .output().unwrap();
        assert!(
            output.status.success(),
            "read release manifest: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return serde_json::from_slice(&output.stdout).unwrap();
    }
    // Portable Rust development hosts can check this literal manifest without PowerShell.
    let script = fs::read_to_string(repo.join("scripts/release_common.ps1")).unwrap();
    // The release manifest is a literal PowerShell array. Reject additional assignments,
    // including +=, so an appended filename cannot escape the comparison.
    let folded = script.to_ascii_lowercase();
    let mut assignments =
        folded
            .match_indices("$releasetemplates")
            .filter_map(|(index, variable)| {
                let tail = script[index + variable.len()..].trim_start();
                tail.starts_with(['=', '+', '-']).then_some(tail)
            });
    let assignment = assignments.next().expect("missing $ReleaseTemplates");
    assert!(
        assignments.next().is_none(),
        "multiple $ReleaseTemplates assignments"
    );
    let (list, rest) = assignment
        .strip_prefix('=')
        .unwrap()
        .trim_start()
        .strip_prefix("@(")
        .and_then(|s| s.split_once(')'))
        .expect("literal $ReleaseTemplates array");
    let remainder = rest.lines().next().unwrap_or("").trim();
    assert!(
        remainder.is_empty() || remainder.starts_with('#'),
        "unexpected expression after $ReleaseTemplates array"
    );
    list.split(',')
        .map(|entry| {
            let entry = entry.trim();
            let quote = entry
                .chars()
                .next()
                .filter(|c| matches!(c, '\'' | '"'))
                .expect("quoted template filename");
            entry
                .strip_prefix(quote)
                .unwrap()
                .strip_suffix(quote)
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[test]
fn active_templates_match_release_manifest() {
    let repo = repo_root();
    let mut packaged = release_template_names(repo);
    packaged.sort_unstable();
    let mut active = Vec::new();
    for &(name, contents) in ai_daily_report::operations::TEMPLATES {
        assert_eq!(
            Path::new(name).file_name().and_then(|base| base.to_str()),
            Some(name),
            "template basename"
        );
        active.push(name);
        assert_eq!(
            fs::read(repo.join("templates").join(name)).unwrap(),
            contents.as_bytes(),
            "packaged template bytes for {name}"
        );
        let owners: Vec<_> = production_sources()
            .iter()
            .flat_map(|(path, file)| {
                file.tokens
                    .embeddings
                    .iter()
                    .filter(move |file| *file == name)
                    .map(move |_| path.as_str())
            })
            .collect();
        assert!(
            matches!(
                owners.as_slice(),
                ["daily_report/src/reports/personal.rs"
                    | "daily_report/src/reports/personal/types.rs"]
            ),
            "{name} embedding sites: {owners:?}"
        );
    }
    active.sort_unstable();
    assert!(
        !active.is_empty() && active.windows(2).all(|pair| pair[0] != pair[1]),
        "invalid doctor template list: {active:?}"
    );
    assert_eq!(packaged, active, "release and doctor template filenames");
}

#[test]
fn example_config_loads_and_validates() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    fs::create_dir(&config).unwrap();
    fs::create_dir(temp.path().join("work")).unwrap();
    fs::copy(
        repo_root().join("config/settings.example.yaml"),
        config.join("settings.yaml"),
    )
    .unwrap();
    let env = BTreeMap::from([
        ("DAILY_REPORT_PATHS__WORK_DIR".into(), "work".into()),
        ("DEEPSEEK_API_KEY".into(), "synthetic-test-key".into()),
    ]);
    let loaded =
        ai_daily_report::config::AppConfig::load_with_env(temp.path(), Some(&config), &env)
            .unwrap();
    assert_eq!(
        loaded.paths.work_dir,
        fs::canonicalize(temp.path()).unwrap().join("work")
    );
    assert!(loaded.personal_scan());
}

#[test]
fn powershell_scripts_are_ascii_without_bom() {
    let scripts = repo_root().join("scripts");
    let mut count = 0;
    for entry in walkdir::WalkDir::new(scripts) {
        let entry = entry.unwrap();
        if !entry.file_type().is_file()
            || !entry
                .path()
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ps1"))
        {
            continue;
        }
        let path = entry.path();
        let bytes = fs::read(path).unwrap();
        assert!(
            !bytes.starts_with(&[0xef, 0xbb, 0xbf]),
            "UTF-8 BOM in {}",
            path.display()
        );
        if let Some(offset) = bytes.iter().position(|byte| !byte.is_ascii()) {
            panic!("non-ASCII byte at offset {offset} in {}", path.display());
        }
        count += 1;
    }
    assert!(count > 0, "no PowerShell scripts checked");
    println!("{count} ASCII PowerShell scripts without a BOM");
}

#[test]
fn workspace_module_complexity() {
    let files = production_sources();
    let total: usize = files.values().map(|file| file.lines).sum();
    println!(
        "Production source: {total} lines across {} files",
        files.len()
    );
    let baseline: BTreeMap<String, complexity::Metrics> =
        serde_json::from_str(include_str!("architecture_contracts/complexity.json"))
            .expect("invalid module complexity baseline");
    let mut actual = BTreeMap::new();
    let mut locations = Vec::new();
    for (target, graph) in workspace_graphs() {
        let src = target.rsplit_once('/').unwrap().0;
        for (owner, measurement) in &graph.complexity {
            let metrics = measurement.metrics;
            let key = format!("{target}::{owner}");
            println!("\"{key}\": {}", serde_json::to_string(&metrics).unwrap());
            locations.push((key.clone(), src, measurement));
            actual.insert(key, metrics);
        }
    }
    let changes = complexity::violations(&baseline, &actual);
    for (key, src, measurement) in locations {
        if !changes.is_empty() && baseline.get(&key) == Some(&measurement.metrics) {
            continue;
        }
        for (file, line) in &measurement.deepest {
            println!(
                "nesting {} | {key} | {src}/{file}:{line}",
                measurement.metrics.nesting
            );
        }
    }
    assert!(
        changes.is_empty(),
        "Review module changes against architecture_contracts/complexity.json:\n{}",
        changes.join("\n")
    );
}
