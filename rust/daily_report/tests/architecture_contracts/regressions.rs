use super::{
    build_crate_graph,
    complexity::{violations, Metrics},
    forbidden_dependencies, CrateGraph, Tarjan, ROOT,
};
use std::fs;

fn fixture(files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for (relative, source) in files {
        let file = root.path().join(relative);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source.trim_start_matches('\n')).unwrap();
    }
    root
}

fn dependencies<'a>(graph: &'a CrateGraph, module: &str) -> Vec<&'a str> {
    graph.edges[module].keys().map(String::as_str).collect()
}

#[test]
fn a_grouped_public_reexport_keeps_the_template_engine_owner() {
    let root = fixture(&[(
        "lib.rs",
        "mod reports {
            mod template { pub fn environment() {} }
            pub use template::{environment};
        }
        mod model { mod fit {
            use crate::reports::{environment as env};
            fn check() { env(); }
        } }",
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert!(graph.submodule_edges["model::fit"].contains_key("reports::template"));
}

#[test]
fn package_ownership_uses_the_product_manifest_and_original_cargo_name() {
    let root = fixture(&[
        (
            "Cargo.toml",
            r#"
            [package]
            name = "architecture-probe"
            version = "0.1.0"
            edition = "2021"
            [workspace]
            [dependencies]
            display = { package = "minijinja", version = "3" }
            quick-xml = "0.40"
            [dev-dependencies]
            extra = "1"
            [build-dependencies]
            builder = "1"
        "#,
        ),
        (
            "src/lib.rs",
            r#"
            use display::{Template as View};
            use quick_xml as xml;
            use extra::Helper;
            use builder::Build;
            fn render(t: View) { let _ = xml::Writer::new(t); }
        "#,
        ),
    ]);
    let graphs = super::product_graphs(&super::read_cargo_metadata(root.path()));
    let graph = &graphs["src/lib.rs"];
    assert_eq!(
        graph.direct_dependencies["lib.rs"],
        ["minijinja", "quick-xml"].map(String::from).into()
    );
}

#[test]
fn external_roots_include_grouped_and_renamed_imports_but_ignore_local_modules_and_tests() {
    let root = fixture(&[(
        "lib.rs",
        r#"
        use ::r#first::{Value, Template};
        use second as render;
        extern crate third as renderer;
        mod local { pub struct Field; }
        fn f() { let _ = fourth::Item; let _ = local::Field; }
        #[cfg(test)] use fifth::Value;
    "#,
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(
        graph.external_roots["lib.rs"],
        ["first", "second", "third", "fourth"]
            .map(String::from)
            .into()
    );
}

#[test]
fn direct_methods_exclude_free_calls_fields_and_range_endpoints() {
    let tokens = super::source::ProductionTokens::parse(
        r#"fn f() { let _ = 0..limit(); invoke!(tx.r#commit()); read(tx.status); }"#,
    );
    assert_eq!(tokens.direct_methods, ["commit".to_owned()].into());
    let associated = super::source::ProductionTokens::parse("r#Transaction::r#commit(tx)");
    assert!(associated.uses_member("Transaction::commit", &["rusqlite"]));
}

#[test]
fn snapshot_columns_ignore_method_names_and_range_endpoints() {
    let root = fixture(&[(
        "lib.rs",
        r#"
        fn f(row: Row) {
            let _ = row.snapshot_path();
            let _ = 0..range_end;
            let _ = row.nested.actual_path;
        }
        #[cfg(test)]
        fn test_only(row: Row) { let _ = row.snapshot_path; }
        mod production { fn check(row: Row) { let _ = params![row.r#snapshot_sha256]; } }
    "#,
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(
        graph.field_accesses["lib.rs"],
        ["actual_path", "nested", "snapshot_sha256"]
            .map(String::from)
            .into()
    );
}

#[test]
fn standalone_tests_require_a_test_only_module_with_its_own_source() {
    let root = fixture(&[
        (
            "lib.rs",
            "mod live; mod external; mod switched; mod disabled; mod inline; mod windows; mod product;",
        ),
        ("live.rs", "#[cfg(test)] mod tests;"),
        ("live/tests.rs", "fn helper() {}"),
        (
            "external.rs",
            "#[cfg(test)] #[path = \"../support.rs\"] mod tests;",
        ),
        ("external/tests.rs", "fn unused() {}"),
        (
            "switched.rs",
            "#[cfg(test)] #[cfg_attr(test, path = \"support.rs\")] mod tests;",
        ),
        ("switched/tests.rs", "fn unused() {}"),
        ("disabled.rs", "#[cfg(any())] mod tests;"),
        ("disabled/tests.rs", "fn unused() {}"),
        ("inline.rs", "#[cfg(test)] mod tests {}"),
        ("inline/tests.rs", "fn unused() {}"),
        ("windows.rs", "#[cfg(all(test, windows))] mod tests {}"),
        ("product.rs", "mod tests;"),
        ("product/tests.rs", "pub fn active() {}"),
    ]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(
        graph.standalone_tests,
        [root.path().join("live/tests.rs")].into()
    );
    assert_eq!(
        graph.inline_test_parents,
        [
            root.path().join("inline.rs"),
            root.path().join("windows.rs")
        ]
        .into()
    );
    assert!(graph.non_test_files.contains_key("product/tests.rs"));
}

#[test]
fn parser_identity_rejects_conditional_product_paths_even_with_default_files() {
    for attr in [
        r#"#[cfg_attr(windows, path="foo/tests.rs")]"#,
        r#"#[cfg_attr(unix, allow(dead_code), cfg_attr(not(test), path="foo/tests.rs"))]"#,
    ] {
        let source = format!("#[cfg(test)] mod tests; {attr} mod live;");
        let root = fixture(&[
            ("lib.rs", "mod foo;"),
            ("foo.rs", &source),
            ("foo/live.rs", "pub fn active() {}"),
            ("foo/tests.rs", "pub fn active() {}"),
        ]);
        let result =
            std::panic::catch_unwind(|| build_crate_graph(&root.path().join("lib.rs"), false));
        let Err(error) = result else {
            panic!("accepted {attr}")
        };
        assert!(error
            .downcast_ref::<String>()
            .is_some_and(|msg| msg.contains("conditional module path")));
    }
    let root = fixture(&[
        (
            "lib.rs",
            r#"#[cfg_attr(test, path="alternative.rs")] #[cfg_attr(windows, allow(dead_code))] mod live;"#,
        ),
        ("live.rs", "pub fn active() {}"),
    ]);
    assert!(build_crate_graph(&root.path().join("lib.rs"), false)
        .non_test_files
        .contains_key("live.rs"));
}

#[test]
fn dependencies_include_grouped_imports_root_aliases_and_relative_paths() {
    let root = fixture(&[
        (
            "lib.rs",
            r#"
mod first;
mod second;
mod base { pub struct Token; }
mod reports {
    mod detail {
        fn payload(_: Option<crate::base::Token>) {
            super::super::second::serve();
        }
    }
}
use second::{Api as Renamed};
use self::Renamed as RootAlias;
"#,
        ),
        (
            "first.rs",
            r#"
use {
    crate /* permitted Rust trivia */ :: {
        {base::{self as domain, Token as Payload}},
        RootAlias,
    },
    std::fmt,
};
pub fn apply() {}
"#,
        ),
        (
            "second/mod.rs",
            "mod nested;\npub struct Api;\npub fn serve() {}\n",
        ),
        (
            "second/nested.rs",
            r#"
pub(crate) use super::super::{first::apply};
"#,
        ),
    ]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(dependencies(&graph, "first"), ["base", "second"]);
    assert_eq!(dependencies(&graph, "second"), ["first"]);
    assert_eq!(dependencies(&graph, "reports"), ["base", "second"]);
    assert_eq!(Tarjan::find_cycles(&graph.edges), [vec!["first", "second"]]);
    assert_eq!(
        forbidden_dependencies(&graph, "first", &["base"]),
        ["first -> second (first.rs:1)"]
    );
    assert!(forbidden_dependencies(&graph, "reports", &["base", "second"]).is_empty());
}

#[test]
fn complexity_follows_declared_modules_and_production_scopes() {
    let root = fixture(&[
        (
            "lib.rs",
            r#"
#[path = "arbitrary.rs"]
mod scan;
mod model {
    fn select() {
        #[cfg(test)]
        if true { while false { continue; } }
        match state() {
            #[cfg(test)]
            Some(_) => unreachable!(),
            None if unavailable() => return,
            _ => run(),
        }
    }
}
#[cfg(test)]
mod skipped { fn fake() { if false { return; } } }
"#,
        ),
        (
            "arbitrary.rs",
            r#"
mod nested;
fn route() {
    let Some(value) = input()? else { return };
    if value && ready() { for item in items() { send(item); } }
}
#[test]
fn only_for_tests() { if true { return; } }
"#,
        ),
        ("nested.rs", "fn nested() { read(); }\n"),
    ]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(graph.complexity.len(), 3);
    assert_eq!(graph.complexity[ROOT].metrics, Metrics::default());
    assert_eq!(
        graph.complexity["scan"].metrics,
        Metrics {
            statements: 6,
            branches: 5,
            nesting: 2
        }
    );
    assert_eq!(
        graph.complexity["model"].metrics,
        Metrics {
            statements: 1,
            branches: 3,
            nesting: 1
        }
    );
}

#[test]
fn deepest_locations_keep_ties_across_files_and_skip_test_only_and_shallower_code() {
    let root = fixture(&[
        ("lib.rs", "mod scan;\n"),
        (
            "scan.rs",
            "mod worker;\nfn outer() { if data() { loop { break; } } }\n",
        ),
        (
            "scan/worker.rs",
            r#"fn worker() {
    if ready() {}
    let _ = vec![
        if ready() {
            if first() { 1 } else { 2 }
        } else { 0 }
    ];
    #[cfg(test)]
    if a() { if b() { if c() {} } }
}"#,
        ),
    ]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    let scan = &graph.complexity["scan"];
    assert_eq!(scan.metrics.nesting, 2);
    assert_eq!(
        scan.deepest,
        [("scan.rs".to_owned(), 2), ("scan/worker.rs".to_owned(), 5)].into()
    );
    assert!(graph.complexity[ROOT].deepest.is_empty());
}

#[test]
fn module_growth_cannot_be_offset_by_other_metrics_or_modules() {
    let before = Metrics {
        statements: 10,
        branches: 4,
        nesting: 2,
    };
    let baseline = ["scan", "model", "removed"]
        .map(|name| (name.to_owned(), before))
        .into();
    let after = Metrics {
        statements: 8,
        branches: 5,
        nesting: 3,
    };
    let actual = [
        ("scan".into(), after),
        (
            "model".into(),
            Metrics {
                statements: 11,
                ..Metrics::default()
            },
        ),
        ("new".into(), Metrics::default()),
    ]
    .into();
    assert_eq!(
        violations(&baseline, &actual),
        [
            "model: statements 10 -> 11 (+1)",
            "model: branches 4 -> 0 (-4)",
            "model: nesting 2 -> 0 (-2)",
            "new: missing baseline",
            "scan: statements 10 -> 8 (-2)",
            "scan: branches 4 -> 5 (+1)",
            "scan: nesting 2 -> 3 (+1)",
            "removed: stale baseline"
        ]
    );
    assert!(violations(&baseline, &baseline).is_empty());
}

#[test]
fn test_cfgs_only_remove_their_own_items_and_statements() {
    let root = fixture(&[
        (
            "lib.rs",
            "mod infra;\nmod live;\nmod windows_code;\nmod forbidden;\nmod only_test_file;\n",
        ),
        (
            "infra.rs",
            r#"
#[cfg(test)]
use crate::forbidden::Value;

#[cfg(all(test, windows))]
#[path = "must_not_read.rs"]
mod test_support;

#[cfg_attr(not(test), cfg(test))]
fn excluded_in_production() -> crate::forbidden::Value { todo!() }

#[test]
fn plain_test() { crate::forbidden::call(); }

#[cfg(any(test, windows))]
fn allowed_on_windows() -> crate::windows_code::Value { todo!() }

#[cfg(not(test))]
fn production_after_tests() {
    #[cfg(test)]
    crate::forbidden::call();
    #[cfg(test)]
    let _ = crate::forbidden::Value;
    match 0 {
        #[cfg(test)]
        1 => crate::forbidden::call(),
        _ => crate::live::call(),
    }
}

struct Local;
impl Local {
    #[cfg(test)]
    fn test_helper() { crate::forbidden::call(); }
    fn production_method() -> crate::live::Value { todo!() }
}
"#,
        ),
        ("live.rs", "pub struct Value;\npub fn call() {}\n"),
        ("windows_code.rs", "pub struct Value;\n"),
        ("forbidden.rs", "pub struct Value;\npub fn call() {}\n"),
        (
            "only_test_file.rs",
            "#![cfg(test)]\nmod test_only_support;\n",
        ),
    ]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(dependencies(&graph, "infra"), ["live", "windows_code"]);
    assert!(!graph.edges.contains_key("only_test_file"));
    assert!(!graph.non_test_files.contains_key("only_test_file.rs"));
    assert!(!graph.complexity.contains_key("only_test_file"));
    assert_eq!(
        graph.complexity["infra"].metrics,
        Metrics {
            statements: 3,
            branches: 1,
            nesting: 1,
        }
    );

    let source = &graph.non_test_files["infra.rs"];
    assert!(!source.contains("forbidden"));
    assert!(!source.contains("must_not_read"));
    assert!(source.contains("crate::live::call()"));
    assert!(source.contains("fn production_method()"));
    assert_eq!(source.lines().count(), 18);
}

#[test]
fn crate_roots_and_module_declarations_define_the_graph() {
    let root = fixture(&[
        (
            "lib.rs",
            r#"
#[path = "other/layout.rs"]
mod infra;
mod forbidden {}
mod std {}
mod macro_input { pub const VALUE: u8 = 1; }
mod macro_group { pub const VALUE: u8 = 2; }
mod tests;
pub struct ReportError;
"#,
        ),
        (
            "other/layout.rs",
            r##"
mod nested;
use crate::ReportError;
use ::std::fmt;
mod forbidden {}
use self::forbidden as local;
fn macro_arguments() {
    assert!(matches!(crate::macro_input::VALUE, 1));
    assert!({
        use crate::{macro_group::VALUE};
        VALUE == 2
    });
    assert_eq!("crate::forbidden", "crate::forbidden");
}
const TEXT: &str = r#"crate::forbidden and use crate::{forbidden};"#;
const BYTE: u8 = b'"';
// use crate::forbidden;
/* nested /* comment */ crate::forbidden */
"##,
        ),
        (
            "other/nested.rs",
            r#"
fn sibling() -> crate::tests::Value { todo!() }
"#,
        ),
        ("tests.rs", "pub struct Value;\n"),
        ("orphan.rs", "mod file_does_not_exist;\n"),
        (
            "main.rs",
            r#"
mod runtime;
use ai_daily_report::{config::AppConfig, run::App};
use runtime::run;
fn main() { run(); }
"#,
        ),
        ("runtime.rs", "pub fn run() {}\n"),
    ]);
    let library = build_crate_graph(&root.path().join("lib.rs"), false);
    let binary = build_crate_graph(&root.path().join("main.rs"), true);
    assert_eq!(
        dependencies(&library, "infra"),
        ["crate::ReportError", "macro_group", "macro_input", "tests"]
    );
    assert!(!library.edges.contains_key("orphan"));
    assert!(!library.edges.contains_key("runtime"));
    assert!(!library.non_test_files.contains_key("runtime.rs"));
    assert!(!binary.edges.contains_key("infra"));
    assert!(!binary.non_test_files.contains_key("lib.rs"));
    assert_eq!(
        binary.workspace_edges[super::ROOT]
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["ai_daily_report::config", "ai_daily_report::run"]
    );
    assert!(Tarjan::find_cycles(&library.edges).is_empty());
    assert!(Tarjan::find_cycles(&binary.edges).is_empty());
}

#[test]
fn documented_layers_require_ownership_and_reject_upward_dependencies() {
    let root = fixture(&[
        (
            "lib.rs",
            "mod leaf;\nmod other_leaf;\nmod service;\nmod unassigned;\n",
        ),
        (
            "leaf.rs",
            "use crate::{other_leaf::Other, service::Service};",
        ),
        ("other_leaf.rs", "pub struct Other;"),
        (
            "service.rs",
            "use crate::other_leaf::Other;\npub struct Service;",
        ),
        ("unassigned.rs", ""),
    ]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(
        super::layer_violations(
            &graph,
            &[&["leaf", "other_leaf"], &["service", super::ROOT]]
        ),
        [
            "leaf (L0) -> service (L1) (leaf.rs:1)",
            "module unassigned has no layer assignment",
        ]
    );
}

#[test]
fn root_definitions_and_glob_exports_preserve_real_cycles() {
    let root = fixture(&[(
        "lib.rs",
        r#"
pub struct Foundation;
pub struct Wrapper;
impl root_alias::Wrapper {
    pub fn visit() { leaf(); }
}
fn hex() -> &'static str {
    let upper = "hex";
    upper
}
pub fn hash() -> &'static str { hex() }

mod upper {
    pub struct Exported;
    pub fn leaf() {}
    pub fn local() -> crate::Foundation { crate::Foundation }
    pub fn depends_on_impl() { super::Wrapper::visit(); }
}
pub use upper::*;
use crate as root_alias;

mod from_glob {
    pub fn parse() -> crate::Exported { crate::Exported }
}
mod from_module_alias {
    use crate as root;
    pub fn parse() -> root::upper::Exported { root::upper::Exported }
}
mod from_root_alias {
    pub fn parse() -> crate::root_alias::upper::Exported { crate::root_alias::upper::Exported }
}
mod from_block_alias {
    pub fn parse() { use crate as root; root::upper::leaf(); }
}
mod from_root_definition {
    pub fn hash() -> &'static str { crate::hash() }
}
"#,
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(dependencies(&graph, super::ROOT), ["upper"]);
    assert_eq!(dependencies(&graph, "crate::hash"), ["crate::hex"]);
    assert!(dependencies(&graph, "crate::hex").is_empty());
    assert_eq!(
        dependencies(&graph, "from_root_definition"),
        ["crate::hash"]
    );
    for owner in [
        "from_glob",
        "from_module_alias",
        "from_root_alias",
        "from_block_alias",
    ] {
        assert_eq!(dependencies(&graph, owner), ["upper"]);
    }
    assert_eq!(
        dependencies(&graph, "upper"),
        ["crate::Foundation", "crate::Wrapper"]
    );
    assert_eq!(
        Tarjan::find_cycles(&graph.edges),
        [vec!["crate::Wrapper", "upper"]]
    );
}

#[test]
fn wire_enum_reexports_keep_the_dependency_on_the_declaring_module() {
    let root = fixture(&[(
        "lib.rs",
        r#"
macro_rules! wire_enum {
    (pub enum $name:ident { $var:ident => $value:literal }) => { pub enum $name { $var } };
}
mod api { pub use crate::labels::*; }
mod labels {
    wire_enum! { pub enum Status { Success => "success" } }
    pub fn record(_: crate::client::Entry) {}
}
mod client {
    pub struct Entry;
    pub type Status = crate::api::Status;
}
"#,
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert!(graph.submodule_edges["client"].contains_key("labels"));
    assert!(!Tarjan::find_cycles(&graph.submodule_edges).is_empty());
}

#[test]
fn binary_root_helpers_belong_to_the_entry_layer_without_fabricating_cycles() {
    let root = fixture(&[
        (
            "Cargo.toml",
            "[package]\nname='architecture-probe'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
        ),
        ("src/lib.rs", "pub fn helper() {}"),
        (
            "src/bin/tool.rs",
            r#"
mod reader {
    pub(super) fn start() { super::helper(); }
}
fn helper() {}
fn main() { reader::start(); }
"#,
        ),
    ]);
    let graphs = super::product_graphs(&super::read_cargo_metadata(root.path()));
    assert!(!graphs["src/lib.rs"].binary_entry);
    let graph = &graphs["src/bin/tool.rs"];
    assert_eq!(dependencies(graph, super::ROOT), ["reader"]);
    assert_eq!(dependencies(graph, "reader"), ["crate::helper"]);
    assert!(Tarjan::find_cycles(&graph.edges).is_empty());
    assert_eq!(
        super::layer_violations(graph, &[&["reader"], &[super::ROOT]]),
        ["reader (L0) -> crate::helper (L1) (tool.rs:2)"]
    );
}

#[test]
fn workspace_package_policy_rejects_reverse_imports_and_accepts_entry_dependencies() {
    let root = fixture(&[
        ("main.rs", "extern crate ai_daily_report as report;\nuse daily_parsers::read;\nfn main() { report::run(); read(); }\n"),
        ("lib.rs", "pub fn wrong() { pdf_worker::run(); }\n"),
    ]);
    let entry = build_crate_graph(&root.path().join("main.rs"), true);
    let parser = build_crate_graph(&root.path().join("lib.rs"), false);
    assert!(super::workspace_dependency_violations("daily_report/src/main.rs", &entry).is_empty());
    assert_eq!(
        super::workspace_dependency_violations("pdf_worker/src/main.rs", &entry),
        ["pdf_worker/src/main.rs: <crate root> -> ai_daily_report (disallowed workspace dependency, main.rs:1)"]
    );
    assert_eq!(
        super::workspace_dependency_violations("daily_parsers/src/lib.rs", &parser),
        ["daily_parsers/src/lib.rs: crate::wrong -> pdf_worker::run (disallowed workspace dependency, lib.rs:1)"]
    );
}

#[test]
fn clap_arguments_record_dependencies_of_active_fields() {
    let root = fixture(&[(
        "lib.rs",
        r#"
mod types {
    pub const DEFAULT_TIMEZONE: &str = "Asia/Shanghai";
}
mod forbidden {
    pub const VALUE: &str = "test";
    pub fn reverse(args: crate::infra::Args) { let _ = args; }
}
mod infra {
    #[derive(clap::Args)]
    pub struct Args {
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new([crate::types::DEFAULT_TIMEZONE]))]
        pub timezone: String,
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new([crate::forbidden::VALUE]))]
        #[cfg(test)]
        pub test_field: String,
    }
}
"#,
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(dependencies(&graph, "infra"), ["types"]);
    assert_eq!(
        forbidden_dependencies(&graph, "infra", &[]),
        ["infra -> types (lib.rs:11)"]
    );
    assert!(Tarjan::find_cycles(&graph.edges).is_empty());
}

#[test]
fn macro_arguments_visit_production_expressions_and_patterns() {
    let root = fixture(&[(
        "lib.rs",
        r#"
mod upper {
    pub fn test_only() -> bool { crate::lower::check(); true }
}
mod format_args {
    pub const LIMIT: usize = 3;
}
mod json_data {
    pub const VALUE: u8 = 1;
}
mod lower {
    pub fn check() {
        let text = stringify!(crate::upper::Unknown);
        assert!({
            #[cfg(test)]
            let _ = crate::upper::test_only();
            matches!(3, crate::format_args::LIMIT)
        });
        let _ = serde_json::json!({
            "value": [crate::json_data::VALUE],
            "extra": vec![if ready()? { 1 } else { 0 }],
            "literal": stringify!(crate::upper::Unknown),
            "text": text
        });
    }
}
"#,
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert_eq!(dependencies(&graph, "lower"), ["format_args", "json_data"]);
    assert_eq!(graph.complexity["lower"].metrics.branches, 2);
    assert_eq!(graph.complexity["lower"].metrics.nesting, 1);
    assert!(!graph.non_test_files["lib.rs"].contains("crate::upper::test_only"));
    assert!(Tarjan::find_cycles(&graph.edges).is_empty());
}

#[test]
fn sibling_cycle_is_visible_beneath_an_acyclic_top_level() {
    let root = fixture(&[
        ("lib.rs", "mod a;"),
        ("a.rs", "mod x; mod y;"),
        (
            "a/x.rs",
            "use super::y as peer; pub fn left() { peer::right(); }",
        ),
        ("a/y.rs", "pub fn right() { crate::a::x::left(); }"),
    ]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    assert!(Tarjan::find_cycles(&graph.edges).is_empty());
    assert_eq!(
        Tarjan::find_cycles(&graph.submodule_edges),
        [vec!["a::x", "a::y"]]
    );
    assert_eq!(graph.submodule_edges["a::x"]["a::y"], "a/x.rs:1");
    assert_eq!(graph.submodule_edges["a::y"]["a::x"], "a/y.rs:1");
}

#[test]
fn nested_globs_and_aliases_resolve_to_the_defining_submodule() {
    let root = fixture(&[(
        "lib.rs",
        r#"
mod a {
    pub mod leaf { pub fn fetch() {} }
    mod middle { pub use super::leaf::*; }
    mod api { pub use super::middle::*; }
    mod consumer {
        use super::api::*;
        pub fn read() { fetch(); }
    }
    mod block_alias {
        pub fn nested() { use super::super as base; base::a::leaf::fetch(); }
    }
    fn call() { self::consumer::read(); }
    #[cfg(test)] mod reversed { fn test_only() { super::call(); } }
}

"#,
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    let edges = &graph.submodule_edges;
    assert_eq!(
        edges["a::consumer"].keys().collect::<Vec<_>>(),
        ["a::api", "a::leaf"]
    );
    assert_eq!(edges["a"].keys().collect::<Vec<_>>(), ["a::consumer"]);
    assert_eq!(
        edges["a::block_alias"].keys().collect::<Vec<_>>(),
        ["a::leaf"]
    );
    assert!(edges["a::leaf"].is_empty());
    assert!(!edges.contains_key("a::reversed"));
    assert!(Tarjan::find_cycles(edges).is_empty());
}

#[test]
fn a_reexport_retains_both_the_named_api_and_the_defining_module() {
    let root = fixture(&[(
        "lib.rs",
        r#"
mod a {
    mod x {
        pub use super::leaf::{self as api, Task};
        pub fn call() { super::y::back(); }
    }
    mod y { pub fn back() { super::x::Task::work(); } }
    mod reader { pub fn call() { super::x::api::Task::work(); } }
    pub mod leaf { pub struct Task; impl Task { pub fn work() {} } }
}
"#,
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    let edges = &graph.submodule_edges;
    assert_eq!(
        edges["a::y"].keys().collect::<Vec<_>>(),
        ["a::leaf", "a::x"]
    );
    assert_eq!(
        edges["a::reader"].keys().collect::<Vec<_>>(),
        ["a::leaf", "a::x"]
    );
    assert_eq!(Tarjan::find_cycles(edges), [vec!["a::x", "a::y"]]);
}

#[test]
fn ownership_paths_follow_explicit_import_aliases_in_their_lexical_scope() {
    let root = fixture(&[
        ("lib.rs", "mod config { pub enum ReportProfile { Personal } } mod direct; mod grouped; mod allowed; mod values; mod relative;"),
        ("direct.rs", r#"
            use crate::config::ReportProfile as Profile;
            fn gate(c: &AppConfig) { let _ = c.personal_scan(); let _ = c.report.profile == Profile::Personal; }
        "#),
        ("grouped.rs", r#"
            fn gate(c: &AppConfig) {
                use crate::{config::{ReportProfile as Profile}};
                let _ = matches!(c.report.profile, Profile::Personal);
                use rusqlite::Connection as Db;
                let _ = Db::open("test");
                use rusqlite::Transaction as Tx;
                let _ = Tx::commit(tx);
                use ::chrono::FixedOffset as Offset;
                let _ = Offset::east_opt(0);
            }
        "#),
        ("allowed.rs", r#"
            use crate::config::ReportProfile as Profile;
            fn gate(c: &AppConfig) { let personal = c.personal_scan(); if personal {} }
            fn other() { use crate::other::Mode as Profile; let _ = Profile::Personal; }
            fn local() { enum Profile { Personal } let _ = Profile::Personal; }
            fn generic<Profile: Flag>(_: Profile::Personal) {}
            mod config { pub enum ReportProfile { Personal } }
            fn same_module() { use self::config::ReportProfile as Local; let _ = Local::Personal; }
            fn unrelated() {
                use crate::other::{Connection as Db, ReportProfile as P};
                let _ = Db::open(); let _ = P::Personal;
            }
            mod inner { enum Profile { Personal } fn other() { let _ = Profile::Personal; } }
        "#),
        ("values.rs", r#"
            use crate::config::ReportProfile as Mode;
            fn check() { fn Mode() {} let _ = Mode::Personal; }
        "#),
        ("relative.rs", r#"
            use super::config::ReportProfile as Profile;
            fn gate() { let _ = Profile::Personal; }
        "#),
    ]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    let facts_for = |file: &str| {
        let mut facts = super::source::ProductionTokens::parse(&graph.non_test_files[file]);
        facts
            .associated_paths
            .extend(graph.aliased_paths[file].iter().cloned());
        facts
    };
    for file in ["direct.rs", "grouped.rs", "values.rs", "relative.rs"] {
        assert!(
            facts_for(file).uses_member("ReportProfile::Personal", &["crate::config"]),
            "{file}"
        );
    }
    let grouped = facts_for("grouped.rs");
    assert!(grouped.uses_member("Connection::open", &["rusqlite"]));
    assert!(grouped.uses_member("Transaction::commit", &["rusqlite"]));
    assert!(grouped.uses_member("FixedOffset::east_opt", &["chrono"]));
    let allowed = facts_for("allowed.rs");
    assert!(!allowed.uses_member("ReportProfile::Personal", &["crate::config"]));
    assert!(!allowed.uses_member("Connection::open", &["rusqlite"]));
}

#[test]
fn registry_ownership_checks_the_write_target_and_retains_read_only_joins() {
    for sql in [
        "REPLACE INTO indexed_reports(a) VALUES (?)",
        "INSERT OR REPLACE INTO main.[indexed_reports](a) VALUES (?)",
        "update OR IGNORE INDEXED_REPORTS set raw_sha256=?",
        "delete FROM indexed_reports WHERE kind=?",
        "UPDATE /* registry */ \"main\".`indexed_reports` SET fragments=?",
        "DELETE -- obsolete\n FROM [indexed_reports] WHERE kind=?",
        "SELECT 'it''s ready'; INSERT INTO indexed_reports(a) VALUES (?)",
    ] {
        assert!(super::writes_indexed_reports(sql), "{sql}");
    }
    for sql in [
        "SELECT * FROM indexed_reports",
        "SELECT * FROM fragments JOIN indexed_reports USING(kind,report_key)",
        "DELETE FROM indexed_reports_backup",
        "DELETE FROM indexed_reports备份",
        "SELECT 'text: UPDATE indexed_reports SET a=1'",
        "SELECT 1 /* DELETE FROM indexed_reports */",
        "SELECT 1 -- REPLACE INTO indexed_reports",
        "UPDATE other SET note='it''s a DELETE FROM indexed_reports'",
    ] {
        assert!(!super::writes_indexed_reports(sql), "{sql}");
    }
}

#[test]
fn registry_ownership_distinguishes_sqlite_target_positions() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE indexed_reports(fragments INTEGER);
        ATTACH DATABASE ':memory:' AS indexed_reports;
        CREATE TABLE indexed_reports.other_table(fragments INTEGER);",
    )
    .unwrap();
    let mut mismatches = Vec::new();
    for (sql, expected) in [
        ("DELETE FROM 'indexed_reports'", true),
        ("UPDATE main.'indexed_reports' SET fragments=1", true),
        ("DELETE FROM indexed_reports.other_table", false),
        ("SELECT 'indexed_reports'", false),
    ] {
        db.prepare(sql).unwrap();
        if super::writes_indexed_reports(sql) != expected {
            mismatches.push(sql);
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

#[test]
fn metadata_ownership_distinguishes_direct_values_from_conditional_receipts() {
    let update = "ON CONFLICT(key) DO UPDATE SET value=excluded.value";
    let direct = format!("INSERT INTO main.[report_metadata](key,value) VALUES(?,?) {update}");
    assert!(super::sql::upserts_metadata_values(&direct));
    let nested = "INSERT INTO report_metadata VALUES(?, (SELECT value FROM runs WHERE id=?))";
    assert!(super::sql::upserts_metadata_values(&format!(
        "{nested} {update}"
    )));
    assert!(super::sql::upserts_metadata_values(&format!(
        "{nested} ON CONFLICT(key) DO UPDATE SET value=(SELECT 1 WHERE (?))"
    )));
    assert!(super::sql::upserts_metadata_values(
        "insert /* test */ into 'report_metadata' values(?,?) ON CONFLICT (key) DO UPDATE SET value=?"
    ));
    for sql in [
        format!("{direct} WHERE ?"),
        format!("{nested} {update} WHERE EXISTS(SELECT 1 WHERE ?)"),
        format!("INSERT INTO report_metadata SELECT key,value FROM runs WHERE status=? {update}"),
        format!("INSERT INTO report_metadata_backup VALUES(?,?) {update}"),
        format!("INSERT INTO report_metadata.other VALUES(?,?) {update}"),
        format!("INSERT INTO other VALUES(?,?) {update}; SELECT * FROM report_metadata"),
        format!("SELECT '{direct}'"),
        format!("/* {direct} */ INSERT OR IGNORE INTO report_metadata VALUES(?,?)"),
    ] {
        assert!(!super::sql::upserts_metadata_values(&sql), "{sql}");
    }
}

#[test]
fn phase_ownership_matches_whole_sets_in_any_order() {
    let expected = &["'generating'", "'prepared'"];
    assert!(super::has_phase_set(
        "r.phase IN ( 'prepared', 'generating' )",
        expected
    ));
    assert!(super::has_phase_set(
        "phase in ('generating','prepared')",
        expected
    ));
    assert!(!super::has_phase_set(
        "phase IN ('prepared','generating','db_committed')",
        expected
    ));
    assert!(!super::has_phase_set(
        "status IN ('prepared','generating')",
        expected
    ));
}

#[test]
fn phase_ownership_handles_qualified_names_and_ignores_comments_and_data() {
    let expected = &["'generating'", "'prepared'"];
    for sql in [
        "r.\"phase\" In ( 'prepared', /* waiting */ 'generating' )",
        "r.[PHASE] -- active\n IN ('generating','prepared')",
        "r.`phase` IN ('other') OR phase IN ('generating', 'prepared')",
    ] {
        assert!(super::has_phase_set(sql, expected), "{sql}");
    }
    for sql in [
        "previous_phase IN ('prepared', 'generating')",
        ":phase IN ('prepared','generating')",
        "@phase IN ('prepared','generating')",
        "$phase IN ('prepared','generating')",
        "note LIKE 'phase in (''prepared'',''generating'')'",
        "/* phase IN ('prepared','generating') */ SELECT 1",
        "phase IN ('prepared','generat ing')",
        "phase IN ('prepared','GENERATING')",
    ] {
        assert!(!super::has_phase_set(sql, expected), "{sql}");
    }
}

#[test]
fn label_sets_keep_arrays_and_patterns_separate() {
    let facts = super::source::ProductionTokens::parse(
        r#"
        let _ = ["a", "b"];
        let _ = ["c", "d", lookup("a")];
        let _ = matches!(s, "" | "d" | "c");
        let _ = value["b"] == "a";
        "#,
    );
    let ab = std::collections::BTreeSet::from(["a", "b"].map(String::from));
    let cd = std::collections::BTreeSet::from(["c", "d"].map(String::from));
    assert_eq!(facts.label_sets, [ab, cd.clone(), cd]);
}

#[test]
fn object_keys_do_not_mix_readers_or_nested_values() {
    let facts = super::source::ProductionTokens::parse(
        r#"
        let _ = value["retryable"];
        let _ = json!({"error_code": "code", "sub": {"retryable": true}});
        let _ = json!({"retryable": false, "error_code": code});
    "#,
    );
    assert_eq!(facts.object_keys.len(), 3);
    assert_eq!(
        facts
            .object_keys
            .iter()
            .filter(|keys| keys.contains("error_code") && keys.contains("retryable"))
            .count(),
        1
    );
}

#[test]
#[should_panic(
    expected = "production include in parser exclusions: src/lib.rs -> src/pdf/tests.rs"
)]
fn parser_identity_rejects_resources_backed_by_excluded_test_modules() {
    let root = fixture(&[
        (
            "src/lib.rs",
            r#"const _: &[u8] = include_bytes!("pdf/../pdf/tests.rs");"#,
        ),
        ("src/pdf/tests.rs", "fn helper() {}"),
    ]);
    let graph = build_crate_graph(&root.path().join("src/lib.rs"), false);
    let tokens = super::source::ProductionTokens::parse(&graph.non_test_files["lib.rs"]);
    super::check_embedded_inputs(
        &root.path().canonicalize().unwrap(),
        "src/lib.rs",
        &tokens,
        &|path| path.starts_with("src"),
        &["src/pdf/tests.rs".to_owned()].into(),
    );
}

#[test]
fn parser_identity_finds_direct_and_nested_includes_only_in_production() {
    let root = fixture(&[(
        "lib.rs",
        r##"
        #[cfg(test)] const IGNORED: &str = include_str!("ignored.rs");
        const BYTES: &[u8] = std::include_bytes!(r#"foo/tests.rs"#,);
        fn example() {
            sink!(include_str!("foo/../foo/tests.rs"));
            let _ = "include!(\"ignored.rs\")";
            let _ = include_str!(concat!("foo/", "tests.rs"));
        }
        include!("foo/tests.rs");
    "##,
    )]);
    let graph = build_crate_graph(&root.path().join("lib.rs"), false);
    let tokens = super::source::ProductionTokens::parse(&graph.non_test_files["lib.rs"]);
    assert!(tokens.includes_rust);
    assert_eq!(
        tokens.included_files,
        [
            Some("foo/tests.rs".into()),
            Some("foo/../foo/tests.rs".into()),
            None,
            Some("foo/tests.rs".into()),
        ]
    );
}

#[test]
fn ownership_checks_read_rust_tokens_and_template_macro_arguments() {
    let facts = super::source::ProductionTokens::parse(
        r##"
        fn sample() {
            let _ = rusqlite::Connection /* trivia */ :: open::<String>("db");
            let _ = Connection::open_with_flags;
            let _ = "embedded SQL with personal_run:123";
            let _ = r#"\\?\UNC\"#;
            let _ = include_str!(concat!(env!("ROOT"), "/templates/", concat!("daily_", "prompt.md")));
            let _ = active_template!("daily_render_template.md");
            let _ = "include_str!(\"daily_compact_prompt.md\")";
            // include_str!("daily_compact_prompt.md")
        }
    "##,
    );
    assert!(facts.associated_paths.contains("Connection::open"));
    assert!(facts
        .associated_paths
        .contains("Connection::open_with_flags"));
    assert!(facts.strings.contains(r"\\?\UNC\"));
    assert!(facts
        .strings
        .iter()
        .any(|literal| literal.contains("personal_run:")));
    assert_eq!(
        facts.embeddings,
        ["daily_prompt.md", "daily_render_template.md"]
    );
}
