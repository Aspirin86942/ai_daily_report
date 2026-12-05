use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::OnceLock,
};

#[path = "architecture_contracts/regressions.rs"]
mod regressions;
#[path = "architecture_contracts/source.rs"]
mod source;

use source::{build_crate_graph, CrateGraph, ROOT};

const CRATE_ROOTS: [&str; 4] = [
    "daily_report/src/lib.rs",
    "daily_report/src/main.rs",
    "daily_parsers/src/lib.rs",
    "pdf_worker/src/main.rs",
];

fn workspace_graphs() -> &'static BTreeMap<&'static str, CrateGraph> {
    static GRAPHS: OnceLock<BTreeMap<&str, CrateGraph>> = OnceLock::new();
    GRAPHS.get_or_init(|| {
        let rust_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("daily_report lives under rust/");
        CRATE_ROOTS
            .into_iter()
            .map(|root| (root, build_crate_graph(&rust_dir.join(root))))
            .collect()
    })
}

struct Tarjan<'a> {
    edges: &'a BTreeMap<String, BTreeMap<String, String>>,
    index: usize,
    indices: BTreeMap<String, usize>,
    lowlink: BTreeMap<String, usize>,
    stack: Vec<String>,
    on_stack: BTreeSet<String>,
    sccs: Vec<Vec<String>>,
}

impl<'a> Tarjan<'a> {
    fn find_cycles(graph: &'a CrateGraph) -> Vec<Vec<String>> {
        let mut solver = Self {
            edges: &graph.edges,
            index: 0,
            indices: BTreeMap::new(),
            lowlink: BTreeMap::new(),
            stack: Vec::new(),
            on_stack: BTreeSet::new(),
            sccs: Vec::new(),
        };
        for node in graph.edges.keys() {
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
        for component in Tarjan::find_cycles(graph) {
            let mut edges = Vec::new();
            for module in &component {
                for (target, location) in &graph.edges[module] {
                    if component.contains(target) {
                        edges.push(format!("  {module} -> {target} ({location})"));
                    }
                }
            }
            violations.push(format!("{root} {component:?}\n{}", edges.join("\n")));
        }
    }
    assert!(
        violations.is_empty(),
        "module dependency cycles:\n{}",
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

fn workspace_layer_violations(graphs: &BTreeMap<&str, CrateGraph>) -> Vec<String> {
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
        ("reports", &["infra", "scan", "types", REPORT_ERROR][..]),
    ] {
        violations.extend(
            forbidden_dependencies(daily_report, module, allowed)
                .into_iter()
                .map(|edge| format!("daily_report::{edge}")),
        );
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

#[test]
fn single_source_of_truth_invariants() {
    let sources = ["daily_report/src/lib.rs", "daily_report/src/main.rs"]
        .into_iter()
        .flat_map(|root| &workspace_graphs()[root].non_test_files);

    let assert_only_in = |needle: &str, allowed_files: &[&str]| {
        let hits: BTreeSet<_> = sources
            .clone()
            .filter_map(|(rel, prod)| prod.contains(needle).then_some(rel.as_str()))
            .collect();
        assert!(
            !hits.is_empty(),
            "expected SSOT needle `{needle}` to appear in at least one file"
        );
        let unexpected: Vec<_> = hits
            .iter()
            .copied()
            .filter(|rel| {
                !allowed_files.iter().any(|allowed| {
                    if let Some(prefix) = allowed.strip_suffix('*') {
                        rel.starts_with(prefix)
                    } else {
                        *rel == *allowed
                    }
                })
            })
            .collect();
        assert!(
            unexpected.is_empty(),
            "SSOT needle `{needle}` leaked outside {allowed_files:?}: found in {unexpected:?}"
        );
    };

    assert_only_in("FixedOffset::east_opt", &["types.rs"]);
    let prefix_owners: BTreeSet<_> = workspace_graphs()
        .iter()
        .flat_map(|(root, graph)| {
            let (src, _) = root.rsplit_once('/').unwrap();
            graph
                .non_test_files
                .iter()
                .filter(|(_, production)| production.contains(r#"\\?\UNC\"#))
                .map(move |(file, _)| format!("{src}/{file}"))
        })
        .collect();
    assert_eq!(
        prefix_owners,
        BTreeSet::from(["daily_parsers/src/discovery/filter.rs".to_owned()])
    );
    assert_only_in("\"reports.sqlite3\"", &["types.rs"]);
    assert_only_in("\"report_search.sqlite3\"", &["types.rs"]);
    assert_only_in("\"scan_cache_v4.sqlite3\"", &["types.rs"]);
    assert_only_in("\"personal_run:\"", &["store/*"]);
    assert_only_in("\"personal_calls:\"", &["store/*"]);
    assert_only_in("\"personal_summary:\"", &["store/*"]);
    assert_only_in("\"personal_compacted:\"", &["store/*"]);
    assert_only_in(
        "Connection::open_with_flags",
        &["infra/sqlite.rs", "scan/cache/storage.rs"],
    );
}

#[test]
fn workspace_non_test_line_ceiling() {
    // Use the same 927-line allowance measured on b6317659 under the original gate.
    const CEILING: usize = 30_979 + (31_000 - 30_073);

    let mut counted = BTreeSet::new();
    let mut total = 0;
    for (root, graph) in workspace_graphs() {
        let (package, _) = root.split_once('/').unwrap();
        for (file, production) in &graph.non_test_files {
            if counted.insert((package, file)) {
                total += production.lines().count();
            }
        }
    }
    println!(
        "Production source: {total} lines across {} files (limit {CEILING})",
        counted.len()
    );
    assert!(
        total <= CEILING,
        "workspace non-test source lines exceeded ceiling: {total} > {CEILING}"
    );
}
