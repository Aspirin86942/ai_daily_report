use super::{complexity, macro_args, ROOT};
use proc_macro2::{Span, TokenStream, TokenTree};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    ops::Range,
    path::{Path, PathBuf},
};
use syn::{
    parse::{ParseStream, Parser},
    punctuated::Punctuated,
    spanned::Spanned,
    visit::{self, Visit},
    Attribute, Expr, Item, ItemMod, ItemUse, Meta, MetaList, Token, UseTree,
};

#[path = "namespace.rs"]
mod namespace;
use namespace::Names;

pub(super) type Edges = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Default)]
pub(super) struct CrateGraph {
    // Each edge retains one production source location for diagnostics.
    pub(super) edges: Edges,
    pub(super) submodule_edges: Edges,
    pub(super) root_definitions: BTreeMap<String, String>,
    pub(super) binary_entry: bool,
    pub(super) workspace_edges: Edges,
    pub(super) non_test_files: BTreeMap<String, String>,
    pub(super) standalone_tests: BTreeSet<PathBuf>,
    pub(super) inline_test_parents: BTreeSet<PathBuf>,
    pub(super) complexity: BTreeMap<String, complexity::Measurement>,
    pub(super) aliased_paths: BTreeMap<String, BTreeSet<String>>,
    pub(super) external_roots: BTreeMap<String, BTreeSet<String>>,
    pub(super) direct_dependencies: BTreeMap<String, BTreeSet<String>>,
    pub(super) field_accesses: BTreeMap<String, BTreeSet<String>>,
}

struct Reference {
    scope: usize,
    owner: String,
    path: Vec<String>,
    location: String,
    bare_name: bool,
}

struct SourceScan<'a> {
    src: &'a Path,
    graph: CrateGraph,
    references: Vec<Reference>,
    names: Names,
}

fn top_level(owner: &str) -> &str {
    if owner.starts_with("crate::") {
        owner // Independent root definitions share the root source file with the public facade.
    } else {
        owner.split("::").next().unwrap()
    }
}

fn add_edge(edges: &mut Edges, owner: &str, target: &str, location: &str) {
    if owner != target {
        edges
            .entry(owner.into())
            .or_default()
            .entry(target.into())
            .or_insert_with(|| location.into());
    }
}

pub(super) fn build_crate_graph(root_file: &Path, binary_entry: bool) -> CrateGraph {
    let src = root_file
        .parent()
        .expect("crate root has a source directory");
    let mut scan = SourceScan {
        src,
        graph: CrateGraph {
            binary_entry,
            ..CrateGraph::default()
        },
        references: Vec::new(),
        names: Names::default(),
    };
    let root = scan.names.new_module(None, ROOT);
    scan.read_file(
        root_file,
        ModuleScope {
            owner: ROOT.into(),
            namespace: root,
            dir: src.into(),
        },
    );

    for reference in &scan.references {
        let Reference {
            scope,
            owner,
            path,
            location,
            bare_name,
        } = reference;
        if let [alias, member] = path.as_slice() {
            for import in scan.names.renamed_imports(*scope, alias) {
                let (file, _) = location.rsplit_once(':').unwrap();
                scan.graph
                    .aliased_paths
                    .entry(file.into())
                    .or_default()
                    .insert(format!("{import}::{member}"));
            }
        }
        let targets = scan.names.owners(*scope, path, *bare_name);
        let external = path.first().is_some_and(|name| name == "::");
        let path = if external { &path[1..] } else { &path[..] };
        if targets.is_empty() && !bare_name {
            // 汇总未解析为项目内部模块的显式路径首段，覆盖分组导入和改名导入。
            if let Some(name) = path.first() {
                let (file, _) = location.rsplit_once(':').unwrap();
                scan.graph
                    .external_roots
                    .entry(file.into())
                    .or_default()
                    .insert(name.clone());
            }
            if let Some((name, rest)) = path.split_first().filter(|(name, _)| workspace_crate(name))
            {
                let target = rest
                    .first()
                    .map_or_else(|| name.clone(), |item| format!("{name}::{item}"));
                add_edge(
                    &mut scan.graph.workspace_edges,
                    top_level(owner),
                    &target,
                    location,
                );
            }
        }
        // Keep the written top-level API boundary even when its item is re-exported.
        if !external && !bare_name {
            let prefix = path
                .iter()
                .take_while(|s| matches!(s.as_str(), "crate" | "self" | "super"))
                .count()
                + 1;
            if let Some(prefix) = path.get(..prefix) {
                for target in scan.names.owners(*scope, prefix, false) {
                    add_edge(
                        &mut scan.graph.edges,
                        top_level(owner),
                        top_level(&target),
                        location,
                    );
                }
            }
        }
        for target in targets {
            add_edge(
                &mut scan.graph.edges,
                top_level(owner),
                top_level(&target),
                location,
            );
            add_edge(&mut scan.graph.submodule_edges, owner, &target, location);
        }
    }
    scan.graph
}

struct ModuleScope {
    owner: String,
    namespace: usize,
    dir: PathBuf,
}

impl SourceScan<'_> {
    fn read_file(&mut self, file: &Path, scope: ModuleScope) -> bool {
        let rel = file
            .strip_prefix(self.src)
            .expect("module under crate source directory")
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", file.display()));
        let syntax = syn::parse_file(&raw)
            .unwrap_or_else(|error| panic!("failed to parse {}: {error}", file.display()));
        if test_only(&syntax.attrs) {
            return false;
        }

        let mut visitor = SourceVisitor {
            scan: self,
            rel: &rel,
            scope,
            path_attr_dir: file.parent().unwrap().into(),
            span: Span::call_site(),
            disabled: false,
            test_spans: Vec::new(),
            field_accesses: BTreeSet::new(),
            clap_attributes: Vec::new(),
        };
        visitor.visit_module_items(&syntax.items);
        let production = without_test_items(&raw, &mut visitor.test_spans);
        complexity::measure(
            &mut visitor.scan.graph.complexity,
            top_level(&visitor.scope.owner),
            &rel,
            &syntax.items,
            &visitor.test_spans,
        );
        let fields = visitor.field_accesses;
        self.graph
            .field_accesses
            .entry(rel.clone())
            .or_default()
            .extend(fields);
        self.graph.non_test_files.entry(rel).or_insert(production);
        true
    }
}

// Other cfg predicates stay unknown so production code for every target and feature is checked.
fn cfg_without_test(meta: &Meta) -> Option<bool> {
    match meta {
        Meta::Path(path) if path.is_ident("test") => Some(false),
        Meta::List(list) => {
            let predicates = list
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .ok()?;
            let mut values = predicates.iter().map(cfg_without_test);
            if list.path.is_ident("not") && predicates.len() == 1 {
                return values.next().flatten().map(|value| !value);
            }
            let is_all = list.path.is_ident("all");
            if !is_all && !list.path.is_ident("any") {
                return None;
            }
            let mut result = Some(is_all);
            for value in values {
                match value {
                    Some(value) if value != is_all => return Some(value),
                    None => result = None,
                    _ => {}
                }
            }
            result
        }
        _ => None,
    }
}

fn excludes_production(meta: &Meta) -> bool {
    match meta {
        Meta::Path(path) => path.is_ident("test"),
        Meta::List(list) if list.path.is_ident("cfg") => {
            list.parse_args::<Meta>()
                .ok()
                .and_then(|meta| cfg_without_test(&meta))
                == Some(false)
        }
        Meta::List(list) if list.path.is_ident("cfg_attr") => {
            let Ok(args) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            else {
                return false;
            };
            let mut args = args.iter();
            args.next().and_then(cfg_without_test) == Some(true) && args.any(excludes_production)
        }
        _ => false,
    }
}

fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| excludes_production(&attr.meta))
}

fn attribute_named(meta: &Meta, name: &str) -> bool {
    meta.path()
        .get_ident()
        .is_some_and(|id| unraw(&id.to_string()) == name)
}

// 图同时覆盖不同平台和特性。单个模块不能只沿默认路径遍历而漏掉条件覆盖。
fn conditional_module_path(meta: &Meta) -> bool {
    let Meta::List(list) = meta else { return false };
    if !attribute_named(meta, "cfg_attr") {
        return false;
    }
    let args = list
        .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
        .expect("parse cfg_attr on module");
    let mut args = args.iter();
    args.next().and_then(cfg_without_test) != Some(false)
        && args.any(|attr| attribute_named(attr, "path") || conditional_module_path(attr))
}

// 身份排除只接受标准的 #[cfg(test)] mod tests; 。路径覆盖或其他条件
// 会改变实际加载的文件，不能把同目录遗留的 tests.rs 当作该模块。
fn standalone_test_module(module: &ItemMod) -> bool {
    if module.ident != "tests" || module.content.is_some() {
        return false;
    }
    let mut routing = module.attrs.iter().filter(|attr| {
        ["cfg", "cfg_attr", "path"]
            .iter()
            .any(|name| attribute_named(&attr.meta, name))
    });
    routing.next().is_some_and(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Ident>()
                .is_ok_and(|ident| ident == "test")
    }) && routing.next().is_none()
}

fn without_test_items(source: &str, ranges: &mut [Range<usize>]) -> String {
    ranges.sort_unstable_by_key(|span| span.start);
    let mut production = String::with_capacity(source.len());
    let mut end = 0;
    for range in ranges {
        let line_start = source[..range.start].rfind('\n').map_or(0, |pos| pos + 1);
        let line_end = source[range.end..]
            .find('\n')
            .map_or(source.len(), |pos| range.end + pos);
        let whole_lines = source[line_start..range.start].trim().is_empty()
            && source[range.end..line_end].trim().is_empty();
        let (start, stop) = if whole_lines {
            (line_start, (line_end + 1).min(source.len()))
        } else {
            (range.start, range.end)
        };
        if start > end {
            production.push_str(&source[end..start]);
        }
        if !whole_lines {
            production.push(' ');
        }
        end = end.max(stop);
    }
    production.push_str(&source[end..]);
    production
}

fn use_paths(
    tree: &UseTree,
    prefix: &mut Vec<String>,
    visit: &mut impl FnMut(&[String], Option<&str>),
) {
    match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            use_paths(&path.tree, prefix, visit);
            prefix.pop();
        }
        UseTree::Group(group) => {
            for tree in &group.items {
                use_paths(tree, prefix, visit);
            }
        }
        UseTree::Name(name) if name.ident == "self" => {
            visit(prefix, prefix.last().map(String::as_str));
        }
        UseTree::Name(name) => {
            let name = name.ident.to_string();
            prefix.push(name.clone());
            visit(prefix, Some(&name));
            prefix.pop();
        }
        UseTree::Rename(rename) => {
            if rename.ident != "self" {
                prefix.push(rename.ident.to_string());
            }
            visit(prefix, Some(&rename.rename.to_string()));
            if rename.ident != "self" {
                prefix.pop();
            }
        }
        UseTree::Glob(_) => {
            prefix.push("*".into());
            visit(prefix, None);
            prefix.pop();
        }
    }
}

fn unraw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

#[derive(Default)]
pub(super) struct ProductionTokens {
    pub(super) strings: BTreeSet<String>,
    pub(super) label_sets: Vec<BTreeSet<String>>,
    pub(super) object_keys: Vec<BTreeSet<String>>,
    pub(super) associated_paths: BTreeSet<String>,
    pub(super) direct_dependencies: BTreeSet<String>,
    pub(super) direct_methods: BTreeSet<String>,
    pub(super) field_accesses: BTreeSet<String>,
    pub(super) embeddings: Vec<String>,
    pub(super) included_files: Vec<Option<String>>,
    pub(super) includes_rust: bool,
}

impl ProductionTokens {
    pub(super) fn uses_member(&self, member: &str, providers: &[&str]) -> bool {
        self.associated_paths.contains(member)
            || providers.iter().any(|provider| {
                self.associated_paths
                    .contains(&format!("{provider}::{member}"))
            })
    }

    pub(super) fn parse(production: &str) -> Self {
        let mut facts = Self::default();
        facts.collect(production.parse().expect("tokenize production Rust"), false);
        facts
    }

    fn collect(&mut self, stream: TokenStream, label_list: bool) {
        let tokens: Vec<_> = stream.into_iter().collect();
        let mut labels = BTreeSet::new();
        // 只把同一层的 "key": 视作一组，避免将嵌套对象或字段读取误判成重复定义。
        let mut keys = BTreeSet::new();
        for (index, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Literal(literal) => {
                    if let Ok(literal) =
                        syn::parse2::<syn::LitStr>(TokenTree::Literal(literal.clone()).into())
                    {
                        if matches!(tokens.get(index + 1), Some(TokenTree::Punct(p)) if p.as_char() == ':')
                        {
                            keys.insert(literal.value());
                        }
                        let value = literal.value();
                        if label_list && !value.is_empty() {
                            labels.insert(value.clone());
                        }
                        self.strings.insert(value);
                    }
                }
                TokenTree::Group(group) => {
                    // 仅识别同一数组或 matches! 中的非空标签，文件内其他字符串不参与。
                    let is_list = group.delimiter() == proc_macro2::Delimiter::Bracket
                        || matches!(&tokens[..index], [.., TokenTree::Ident(name), TokenTree::Punct(bang)]
                            if name == "matches" && bang.as_char() == '!');
                    self.collect(group.stream(), is_list);
                }
                TokenTree::Ident(name) => match &tokens[index + 1..] {
                    // 识别 .method(...)，包括宏参数，排除 ..function() 的范围上界。
                    [TokenTree::Group(args), ..]
                        if args.delimiter() == proc_macro2::Delimiter::Parenthesis
                            && matches!(&tokens[..index], [before @ .., TokenTree::Punct(dot)]
                                if dot.as_char() == '.' && !matches!(before.last(),
                                    Some(TokenTree::Punct(p)) if p.as_char() == '.')) =>
                    {
                        self.direct_methods
                            .insert(unraw(&name.to_string()).to_owned());
                    }
                    [TokenTree::Punct(a), TokenTree::Punct(b), TokenTree::Ident(method), ..]
                        if a.as_char() == ':' && b.as_char() == ':' =>
                    {
                        self.associated_paths.insert(format!(
                            "{}::{}",
                            unraw(&name.to_string()),
                            unraw(&method.to_string())
                        ));
                    }
                    [TokenTree::Punct(bang), TokenTree::Group(args), ..]
                        if bang.as_char() == '!' =>
                    {
                        let name = name.to_string();
                        let name = unraw(&name);
                        if matches!(name, "include" | "include_str" | "include_bytes") {
                            self.includes_rust |= name == "include";
                            let literal = Punctuated::<syn::LitStr, Token![,]>::parse_terminated
                                .parse2(args.stream())
                                .ok()
                                .filter(|values| values.len() == 1)
                                .map(|values| values[0].value());
                            self.included_files.push(literal);
                        }
                        if !matches!(name, "include_str" | "active_template") {
                            continue;
                        }
                        if let Ok(expr) = syn::parse2::<Expr>(args.stream()) {
                            let suffix = literal_suffix(&expr);
                            if let Some(filename) =
                                suffix.rsplit(['/', '\\']).next().filter(|s| !s.is_empty())
                            {
                                self.embeddings.push(filename.to_owned());
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        if !keys.is_empty() {
            self.object_keys.push(keys);
        }
        if labels.len() > 1 {
            self.label_sets.push(labels);
        }
    }
}

// include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/templates/", "daily_prompt.md"))
// still has a known filename. An unknown component discards only its preceding prefix.
fn literal_suffix(expr: &Expr) -> String {
    fn append(expr: &Expr, suffix: &mut String) {
        match expr {
            Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(value),
                ..
            }) => suffix.push_str(&value.value()),
            Expr::Macro(call) if call.mac.path.is_ident("concat") => {
                if let Ok(parts) = call
                    .mac
                    .parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
                {
                    for part in parts {
                        append(&part, suffix);
                    }
                } else {
                    suffix.clear();
                }
            }
            _ => suffix.clear(),
        }
    }
    let mut suffix = String::new();
    append(expr, &mut suffix);
    suffix
}

fn declaration(item: &Item) -> Option<(String, bool)> {
    let (name, attrs, vis): (_, &[Attribute], _) = match item {
        Item::Const(item) => (&item.ident, &item.attrs, &item.vis),
        Item::Enum(item) => (&item.ident, &item.attrs, &item.vis),
        Item::Fn(item) => (&item.sig.ident, &item.attrs, &item.vis),
        Item::Mod(item) => (&item.ident, &item.attrs, &item.vis),
        Item::Static(item) => (&item.ident, &item.attrs, &item.vis),
        Item::Struct(item) => (&item.ident, &item.attrs, &item.vis),
        Item::Trait(item) => (&item.ident, &item.attrs, &item.vis),
        Item::TraitAlias(item) => (&item.ident, &item.attrs, &item.vis),
        Item::Type(item) => (&item.ident, &item.attrs, &item.vis),
        Item::Union(item) => (&item.ident, &item.attrs, &item.vis),
        Item::Macro(item) if item.mac.path.is_ident("wire_enum") && !test_only(&item.attrs) => {
            // This workspace macro declares a single enum. Its labels are string literals.
            let header = |input: ParseStream<'_>| {
                let attrs = input.call(Attribute::parse_outer)?;
                let visibility: syn::Visibility = input.parse()?;
                input.parse::<Token![enum]>()?;
                let name: syn::Ident = input.parse()?;
                let _: TokenStream = input.parse()?;
                Ok((!test_only(&attrs))
                    .then(|| (name.to_string(), visible_from_parent(&visibility))))
            };
            return header
                .parse2(item.mac.tokens.clone())
                .expect("wire_enum! declaration");
        }
        _ => return None,
    };
    (!test_only(attrs)).then(|| (name.to_string(), visible_from_parent(vis)))
}

fn visible_from_parent(visibility: &syn::Visibility) -> bool {
    match visibility {
        syn::Visibility::Inherited => false,
        syn::Visibility::Restricted(restricted) => !restricted.path.is_ident("self"),
        syn::Visibility::Public(_) => true,
    }
}

fn workspace_crate(name: &str) -> bool {
    matches!(name, "ai_daily_report" | "daily_parsers" | "pdf_worker")
}

struct SourceVisitor<'a, 'src> {
    scan: &'a mut SourceScan<'src>,
    rel: &'a str,
    scope: ModuleScope,
    path_attr_dir: PathBuf,
    span: Span,
    disabled: bool,
    test_spans: Vec<Range<usize>>,
    field_accesses: BTreeSet<String>,
    clap_attributes: Vec<MetaList>,
}

impl SourceVisitor<'_, '_> {
    fn visit_module_items(&mut self, items: &[Item]) {
        let namespace = self.scope.namespace;
        let module = self.scan.names.module_name(namespace).to_owned();
        self.scan
            .graph
            .edges
            .entry(top_level(&module).into())
            .or_default();
        self.scan
            .graph
            .submodule_edges
            .entry(module.clone())
            .or_default();
        for item in items {
            if matches!(item, Item::Mod(_)) {
                continue;
            }
            if let Some((name, public)) = declaration(item) {
                let name = unraw(&name);
                let owner = if namespace == 0 {
                    let owner = if self.scan.graph.binary_entry && name == "main" {
                        ROOT.into()
                    } else {
                        format!("crate::{name}")
                    };
                    self.scan
                        .graph
                        .root_definitions
                        .insert(name.into(), owner.clone());
                    self.scan.graph.edges.entry(owner.clone()).or_default();
                    self.scan
                        .graph
                        .submodule_edges
                        .entry(owner.clone())
                        .or_default();
                    owner
                } else {
                    module.clone()
                };
                self.scan
                    .names
                    .declare_item(namespace, name, &owner, public);
            }
        }
        // Register use aliases before assigning a root impl to its defining type.
        let import = |item: &&Item| matches!(item, Item::Use(_) | Item::ExternCrate(_));
        for item in items
            .iter()
            .filter(import)
            .chain(items.iter().filter(|item| !import(item)))
        {
            if let Some(owner) = self.root_item_owner(item) {
                let previous = std::mem::replace(&mut self.scope.owner, owner);
                self.visit_item(item);
                self.scope.owner = previous;
            } else {
                self.visit_item(item);
            }
        }
    }

    fn root_item_owner(&self, item: &Item) -> Option<String> {
        if self.scope.namespace != 0 {
            return None;
        }
        if let Item::Impl(item) = item {
            let syn::Type::Path(ty) = item.self_ty.as_ref() else {
                return None;
            };
            if ty.qself.is_some() || ty.path.leading_colon.is_some() {
                return None;
            }
            let path = ty
                .path
                .segments
                .iter()
                .map(|s| unraw(&s.ident.to_string()).into())
                .collect::<Vec<_>>();
            return self
                .scan
                .names
                .owners(0, &path, false)
                .into_iter()
                .find(|owner| owner.starts_with("crate::"));
        }
        let (name, _) = declaration(item)?;
        self.scan.graph.root_definitions.get(unraw(&name)).cloned()
    }

    fn visit_module(&mut self, module: &ItemMod) {
        if self.disabled {
            return;
        }
        if test_only(&module.attrs) {
            self.test_spans.push(module.span().byte_range());
            if module.content.is_some() {
                self.scan
                    .graph
                    .inline_test_parents
                    .insert(self.scan.src.join(self.rel));
            } else if standalone_test_module(module) {
                let path = self.scope.dir.join("tests.rs");
                if path.is_file() {
                    self.scan.graph.standalone_tests.insert(path);
                }
            }
            return;
        }
        let ident = module.ident.to_string();
        let name = ident.strip_prefix("r#").unwrap_or(&ident);
        assert!(
            !module.attrs.iter().any(|attr| conditional_module_path(&attr.meta)),
            "conditional module path for {name} in {}: use separate cfg-gated modules with explicit paths",
            self.rel
        );
        let override_path = module.attrs.iter().find_map(|attr| match &attr.meta {
            Meta::NameValue(path) if attribute_named(&attr.meta, "path") => match &path.value {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(path),
                    ..
                }) => Some(path.value()),
                _ => panic!("expected string path in {} for module {name}", self.rel),
            },
            _ => None,
        });
        let namespace = self.scan.names.new_module(Some(self.scope.namespace), name);
        let mut child = ModuleScope {
            owner: self.scan.names.module_name(namespace).into(),
            namespace,
            dir: self.scope.dir.join(name),
        };
        let active = if let Some((_, items)) = &module.content {
            if let Some(path) = override_path {
                child.dir = self.path_attr_dir.join(path);
            }
            let path_attr_dir = std::mem::replace(&mut self.path_attr_dir, child.dir.clone());
            let scope = std::mem::replace(&mut self.scope, child);
            self.visit_module_items(items);
            self.scope = scope;
            self.path_attr_dir = path_attr_dir;
            true
        } else {
            let path = if let Some(path) = override_path {
                let path = self.path_attr_dir.join(path);
                child.dir = path.parent().unwrap().into();
                path
            } else {
                let flat = self.scope.dir.join(format!("{name}.rs"));
                let nested = child.dir.join("mod.rs");
                match (flat.is_file(), nested.is_file()) {
                    (true, false) => flat,
                    (false, true) => nested,
                    _ => panic!(
                        "expected one source file for module {name}: {}, {}",
                        flat.display(),
                        nested.display()
                    ),
                }
            };
            self.scan.read_file(&path, child)
        };
        if active {
            self.scan.names.declare_module(
                self.scope.namespace,
                name,
                namespace,
                visible_from_parent(&module.vis),
            );
        }
    }

    fn visit_import(&mut self, item: &ItemUse) {
        if self.disabled {
            return;
        }
        if test_only(&item.attrs) {
            self.test_spans.push(item.span().byte_range());
            return;
        }
        let mut prefix = Vec::new();
        if item.leading_colon.is_some() {
            prefix.push("::".into());
        }
        use_paths(&item.tree, &mut prefix, &mut |path, binding| {
            self.record_path(path, item.span(), false);
            self.scan.names.import(
                self.scope.namespace,
                binding.map(unraw),
                path.iter().map(|name| unraw(name).into()).collect(),
                visible_from_parent(&item.vis),
            );
        });
    }

    fn record_path(&mut self, path: &[String], span: Span, bare_name: bool) {
        self.scan.references.push(Reference {
            scope: self.scope.namespace,
            owner: self.scope.owner.clone(),
            path: path.iter().map(|name| unraw(name).into()).collect(),
            location: format!("{}:{}", self.rel, span.start().line),
            bare_name,
        });
    }

    fn visit_cfg_scope(&mut self, span: Span, visit: impl FnOnce(&mut Self)) {
        if self.disabled {
            return;
        }
        let previous_span = std::mem::replace(&mut self.span, span);
        let previous_namespace = self.scope.namespace;
        let previous_attributes = self.clap_attributes.len();
        visit(self);
        if self.disabled {
            self.clap_attributes.truncate(previous_attributes);
        } else {
            for args in self.clap_attributes.split_off(previous_attributes) {
                self.visit_clap_arguments(&args);
            }
        }
        self.disabled = false;
        self.span = previous_span;
        self.scope.namespace = previous_namespace;
    }

    fn queue_clap_attribute(&mut self, meta: &Meta) {
        let Meta::List(list) = meta else {
            return;
        };
        if list.path.is_ident("arg") || list.path.is_ident("command") || list.path.is_ident("group")
        {
            self.clap_attributes.push(list.clone());
        } else if list.path.is_ident("cfg_attr") {
            if let Ok(args) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            {
                let mut args = args.iter();
                if args.next().and_then(cfg_without_test) != Some(false) {
                    for attribute in args {
                        self.queue_clap_attribute(attribute);
                    }
                }
            }
        }
    }

    fn visit_clap_arguments(&mut self, list: &MetaList) {
        if let Ok(args) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated) {
            for arg in args {
                match arg {
                    Meta::NameValue(value) => self.visit_expr(&value.value),
                    Meta::List(call) => macro_args::expressions(self, call.tokens),
                    Meta::Path(_) => {}
                }
            }
        }
    }
}

// syn visits a node's attributes before its contents. Keep a disabled node's cfg
// local to that node so later siblings still contribute dependencies and source lines.
macro_rules! cfg_scopes {
    ($($method:ident($node:ty)),* $(,)?) => {$(
        fn $method(&mut self, node: &'ast $node) {
            self.visit_cfg_scope(node.span(), |visitor| visit::$method(visitor, node));
        }
    )*};
}

impl<'ast> Visit<'ast> for SourceVisitor<'_, '_> {
    cfg_scopes!(
        visit_item(Item),
        visit_impl_item(syn::ImplItem),
        visit_trait_item(syn::TraitItem),
        visit_foreign_item(syn::ForeignItem),
        visit_expr(syn::Expr),
        visit_pat(syn::Pat),
        visit_pat_type(syn::PatType),
        visit_local(syn::Local),
        visit_stmt_macro(syn::StmtMacro),
        visit_arm(syn::Arm),
        visit_variant(syn::Variant),
        visit_field(syn::Field),
        visit_field_value(syn::FieldValue),
        visit_field_pat(syn::FieldPat),
        visit_receiver(syn::Receiver),
        visit_type_param(syn::TypeParam),
        visit_const_param(syn::ConstParam),
        visit_lifetime_param(syn::LifetimeParam),
        visit_bare_fn_arg(syn::BareFnArg),
        visit_bare_variadic(syn::BareVariadic),
        visit_variadic(syn::Variadic),
    );

    fn visit_stmt(&mut self, node: &'ast syn::Stmt) {
        if let syn::Stmt::Expr(expr, _) = node {
            // The statement span includes its optional semicolon.
            self.visit_cfg_scope(node.span(), |visitor| visit::visit_expr(visitor, expr));
        } else if !self.disabled {
            visit::visit_stmt(self, node);
        }
    }

    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        if self.disabled {
            return;
        }
        if excludes_production(&attr.meta) {
            self.test_spans.push(self.span.byte_range());
            self.disabled = true;
        } else {
            // A later cfg attribute on this node can still turn it off.
            self.queue_clap_attribute(&attr.meta);
        }
    }

    fn visit_visibility(&mut self, _vis: &'ast syn::Visibility) {
        // pub(in crate::module) sets visibility and does not import or use that module.
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        if self.disabled {
            return;
        }
        let outer = self.scope.namespace;
        let mut items = block
            .stmts
            .iter()
            .filter_map(|stmt| match stmt {
                syn::Stmt::Item(item) => Some(item),
                _ => None,
            })
            .peekable();
        if items.peek().is_some() {
            self.scope.namespace = self.scan.names.new_block(outer);
            for item in items.filter(|item| {
                matches!(
                    item,
                    Item::Enum(_)
                        | Item::Struct(_)
                        | Item::Union(_)
                        | Item::Type(_)
                        | Item::Trait(_)
                        | Item::TraitAlias(_)
                )
            }) {
                if let Some((name, _)) = declaration(item) {
                    self.scan.names.declare_item(
                        self.scope.namespace,
                        unraw(&name),
                        &self.scope.owner,
                        false,
                    );
                }
            }
        }
        visit::visit_block(self, block);
        self.scope.namespace = outer;
    }

    fn visit_generics(&mut self, generics: &'ast syn::Generics) {
        if !self.disabled && generics.type_params().next().is_some() {
            self.scope.namespace = self.scan.names.new_block(self.scope.namespace);
            for param in generics.type_params() {
                self.scan.names.declare_item(
                    self.scope.namespace,
                    unraw(&param.ident.to_string()),
                    &self.scope.owner,
                    false,
                );
            }
        }
        visit::visit_generics(self, generics);
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if self.disabled {
            return;
        }
        if test_only(&item.attrs) {
            self.test_spans.push(item.span().byte_range());
            return;
        }
        let path = if item.ident == "self" {
            vec!["crate".into()]
        } else {
            vec!["::".into(), item.ident.to_string()]
        };
        self.record_path(&path, item.span(), false);
        let name = item
            .rename
            .as_ref()
            .map_or(&item.ident, |(_, alias)| alias)
            .to_string();
        self.scan.names.import(
            self.scope.namespace,
            Some(unraw(&name)),
            path,
            visible_from_parent(&item.vis),
        );
    }

    fn visit_item_mod(&mut self, module: &'ast ItemMod) {
        self.visit_module(module);
    }

    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        self.visit_import(item);
    }

    fn visit_expr_field(&mut self, node: &'ast syn::ExprField) {
        if self.disabled {
            return;
        }
        if let syn::Member::Named(name) = &node.member {
            self.field_accesses
                .insert(unraw(&name.to_string()).to_owned());
        }
        visit::visit_expr_field(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if self.disabled {
            return;
        }
        self.visit_path(&node.path);
        macro_args::visit(self, node);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if self.disabled {
            return;
        }
        let mut segments = Vec::new();
        if path.leading_colon.is_some() {
            segments.push("::".into());
        }
        segments.extend(
            path.segments
                .iter()
                .map(|segment| segment.ident.to_string()),
        );
        self.record_path(&segments, path.span(), segments.len() == 1);
        visit::visit_path(self, path);
    }
}
