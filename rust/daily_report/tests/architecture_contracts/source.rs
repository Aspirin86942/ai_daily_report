use proc_macro2::{Delimiter, Group, Span, TokenStream, TokenTree};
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

pub(super) const ROOT: &str = "<crate root>";

#[derive(Default)]
pub(super) struct CrateGraph {
    // Each edge retains one production source location for diagnostics.
    pub(super) edges: BTreeMap<String, BTreeMap<String, String>>,
    pub(super) root_definitions: BTreeMap<String, String>,
    pub(super) binary_entry: bool,
    pub(super) workspace_edges: BTreeMap<String, BTreeMap<String, String>>,
    pub(super) non_test_files: BTreeMap<String, String>,
}

struct Reference {
    owner: String,
    target: String,
    location: String,
    bare_name: bool,
}

struct SourceScan<'a> {
    src: &'a Path,
    graph: CrateGraph,
    references: Vec<Reference>,
    root_imports: BTreeMap<String, BTreeSet<String>>,
    root_aliases: BTreeSet<String>,
    root_globs: BTreeSet<String>,
    module_exports: BTreeMap<String, BTreeSet<String>>,
}

pub(super) fn build_crate_graph(root_file: &Path) -> CrateGraph {
    let src = root_file
        .parent()
        .expect("crate root has a source directory");
    let mut scan = SourceScan {
        src,
        graph: CrateGraph {
            binary_entry: root_file.file_name().is_some_and(|name| name == "main.rs"),
            ..CrateGraph::default()
        },
        references: Vec::new(),
        root_imports: BTreeMap::new(),
        root_aliases: BTreeSet::new(),
        root_globs: BTreeSet::new(),
        module_exports: BTreeMap::new(),
    };
    scan.graph.edges.insert(ROOT.into(), BTreeMap::new());
    scan.read_file(
        root_file,
        ModuleScope {
            owner: ROOT.into(),
            depth: 0,
            dir: src.into(),
            crate_aliases: BTreeSet::new(),
        },
    );

    scan.bind_root_globs();
    for reference in &scan.references {
        // A bare value/type name cannot refer to a module declaration. In particular,
        // a local "text" in a library helper must not create an edge to mod text.
        if reference.bare_name
            && !scan.graph.root_definitions.contains_key(&reference.target)
            && !scan.root_imports.contains_key(&reference.target)
        {
            continue;
        }
        for target in scan.module_targets(&reference.target) {
            if target != reference.owner {
                scan.graph
                    .edges
                    .get_mut(&reference.owner)
                    .unwrap()
                    .entry(target)
                    .or_insert_with(|| reference.location.clone());
            }
        }
    }
    scan.graph
}

struct ModuleScope {
    owner: String,
    depth: usize,
    dir: PathBuf,
    crate_aliases: BTreeSet<String>,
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

        if scope.depth == 0 {
            for item in &syntax.items {
                if matches!(item, Item::Mod(_)) {
                    continue;
                }
                if let Some((ident, _)) = declaration(item) {
                    let name = ident.to_string();
                    let name = unraw(&name);
                    // Definitions have their own owners. A facade re-export of a module
                    // and a module's use of an unrelated root helper must not form a cycle.
                    let owner = if self.graph.binary_entry && name == "main" {
                        ROOT.to_owned()
                    } else {
                        format!("crate::{name}")
                    };
                    self.graph.edges.entry(owner.clone()).or_default();
                    self.graph.root_definitions.insert(name.to_owned(), owner);
                }
            }
        }

        let mut visitor = SourceVisitor {
            scan: self,
            rel: &rel,
            scope,
            path_attr_dir: file.parent().unwrap().into(),
            span: Span::call_site(),
            disabled: false,
            test_spans: Vec::new(),
            clap_attributes: Vec::new(),
        };
        visitor.visit_module_items(&syntax.items);
        let production = without_test_items(&raw, &mut visitor.test_spans);
        self.graph.non_test_files.entry(rel).or_insert(production);
        true
    }

    fn bind_root_globs(&mut self) {
        // Index direct declarations and named re-exports of the top-level module.
        // Nested, transitive, and macro-generated glob exports need compiler resolution.
        let mut bindings: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for glob in &self.root_globs {
            for module in self.module_targets(glob) {
                if let Some(exports) = self.module_exports.get(&module) {
                    for exported in exports {
                        bindings
                            .entry(exported.clone())
                            .or_default()
                            .insert(module.clone());
                    }
                }
            }
        }
        for (name, targets) in bindings {
            self.root_imports.entry(name).or_insert(targets);
        }
    }

    fn module_targets(&self, target: &str) -> BTreeSet<String> {
        let mut modules = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut pending = vec![target];
        while let Some(name) = pending.pop() {
            if !seen.insert(name) {
                continue;
            }
            if name == "*" {
                modules.extend(
                    self.graph
                        .edges
                        .keys()
                        .filter(|name| *name != ROOT)
                        .cloned(),
                );
            } else if self.graph.edges.contains_key(name) {
                modules.insert(name.to_owned());
            } else if let Some(owner) = self.graph.root_definitions.get(name) {
                modules.insert(owner.clone());
            } else if let Some(imports) = self.root_imports.get(name) {
                pending.extend(imports.iter().map(String::as_str));
            }
        }
        modules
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

fn declaration(item: &Item) -> Option<(&syn::Ident, &syn::Visibility)> {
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
        _ => return None,
    };
    (!test_only(attrs)).then_some((name, vis))
}

fn visible_from_parent(visibility: &syn::Visibility) -> bool {
    match visibility {
        syn::Visibility::Inherited => false,
        syn::Visibility::Restricted(restricted) => !restricted.path.is_ident("self"),
        syn::Visibility::Public(_) => true,
    }
}

fn namespace_aliases<'a>(items: impl Iterator<Item = &'a Item>) -> BTreeSet<String> {
    let mut aliases = BTreeSet::new();
    for item in items {
        match item {
            Item::Use(item) if item.leading_colon.is_none() && !test_only(&item.attrs) => {
                use_paths(&item.tree, &mut Vec::new(), &mut |path, binding| {
                    if matches!(path, [name] if name == "crate") {
                        if let Some(alias) = binding.filter(|name| *name != "_") {
                            aliases.insert(unraw(alias).to_owned());
                        }
                    }
                });
            }
            Item::ExternCrate(item) if item.ident == "self" && !test_only(&item.attrs) => {
                if let Some((_, alias)) = &item.rename {
                    aliases.insert(unraw(&alias.to_string()).to_owned());
                }
            }
            _ => {}
        }
    }
    aliases
}

fn matching_arguments(input: ParseStream<'_>) -> syn::Result<(Expr, syn::Pat, Option<Expr>)> {
    let value = input.parse()?;
    input.parse::<Token![,]>()?;
    let pattern = input.call(syn::Pat::parse_multi_with_leading_vert)?;
    let guard = if input.peek(Token![if]) {
        input.parse::<Token![if]>()?;
        Some(input.parse()?)
    } else {
        None
    };
    if input.peek(Token![,]) {
        input.parse::<Token![,]>()?;
    }
    Ok((value, pattern, guard))
}

fn json_expressions(input: ParseStream<'_>, expressions: &mut Vec<Expr>) -> syn::Result<()> {
    let content;
    let object = if input.peek(syn::token::Brace) {
        syn::braced!(content in input);
        true
    } else if input.peek(syn::token::Bracket) {
        syn::bracketed!(content in input);
        false
    } else {
        expressions.push(input.parse()?);
        return Ok(());
    };
    while !content.is_empty() {
        if object {
            expressions.push(content.parse()?);
            content.parse::<Token![:]>()?;
        }
        json_expressions(&content, expressions)?;
        if !content.is_empty() {
            content.parse::<Token![,]>()?;
        }
    }
    Ok(())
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
    clap_attributes: Vec<MetaList>,
}

impl SourceVisitor<'_, '_> {
    fn visit_module_items(&mut self, items: &[Item]) {
        self.scope.crate_aliases = namespace_aliases(items.iter());
        if self.scope.depth == 0 {
            self.scan.root_aliases.clone_from(&self.scope.crate_aliases);
        }
        for item in items {
            if self.scope.depth == 1 {
                if let Some((ident, visibility)) = declaration(item) {
                    if visible_from_parent(visibility) {
                        self.export_name(&ident.to_string());
                    }
                }
            }
            match item {
                Item::Mod(module) => self.visit_module(module, self.scope.depth == 0),
                Item::Use(item) => self.visit_import(item, true),
                _ => self.visit_owned_item(item),
            }
        }
    }

    fn export_name(&mut self, name: &str) {
        self.scan
            .module_exports
            .entry(self.scope.owner.clone())
            .or_default()
            .insert(unraw(name).to_owned());
    }

    fn visit_owned_item(&mut self, item: &Item) {
        let root_owner = if self.scope.depth == 0 {
            self.root_item_owner(item).cloned()
        } else {
            None
        };
        if let Some(owner) = root_owner {
            let previous = std::mem::replace(&mut self.scope.owner, owner);
            self.visit_item(item);
            self.scope.owner = previous;
        } else {
            self.visit_item(item);
        }
    }

    fn root_item_owner(&self, item: &Item) -> Option<&String> {
        let name = if let Item::Impl(item) = item {
            let syn::Type::Path(ty) = item.self_ty.as_ref() else {
                return None;
            };
            if ty.qself.is_some() || ty.path.leading_colon.is_some() {
                return None;
            }
            let path: Vec<_> = ty
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            let [name] = self.root_path(&path)? else {
                return None;
            };
            name.clone()
        } else {
            declaration(item)?.0.to_string()
        };
        self.scan.graph.root_definitions.get(unraw(&name))
    }

    fn root_path<'path>(&self, path: &'path [String]) -> Option<&'path [String]> {
        let (head, rest) = path.split_first()?;
        let alias_in_scope = |name: &str| self.scope.crate_aliases.contains(unraw(name));
        let root = match head.as_str() {
            "crate" => rest,
            "self" if self.scope.depth == 0 => rest,
            "self" if rest.first().is_some_and(|name| alias_in_scope(name)) => &rest[1..],
            "super" => {
                let parents = path.iter().take_while(|name| *name == "super").count();
                (parents == self.scope.depth).then_some(&path[parents..])?
            }
            alias if alias_in_scope(alias) => rest,
            _ if self.scope.depth == 0 => path,
            _ => return None,
        };
        let aliases = root
            .iter()
            .take_while(|name| self.scan.root_aliases.contains(unraw(name)))
            .count();
        Some(&root[aliases..])
    }

    fn visit_module(&mut self, module: &ItemMod, top_level: bool) {
        if self.disabled {
            return;
        }
        if test_only(&module.attrs) {
            self.test_spans.push(module.span().byte_range());
            return;
        }
        let ident = module.ident.to_string();
        let name = ident.strip_prefix("r#").unwrap_or(&ident);
        let override_path = module.attrs.iter().find_map(|attr| match &attr.meta {
            Meta::NameValue(path) if path.path.is_ident("path") => match &path.value {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(path),
                    ..
                }) => Some(path.value()),
                _ => panic!("expected string path in {} for module {name}", self.rel),
            },
            _ => None,
        });
        let mut child = ModuleScope {
            owner: if top_level {
                name.into()
            } else {
                self.scope.owner.clone()
            },
            depth: self.scope.depth + 1,
            dir: self.scope.dir.join(name),
            crate_aliases: BTreeSet::new(),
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
        if active && top_level {
            self.scan.graph.edges.entry(name.into()).or_default();
        }
    }

    fn visit_import(&mut self, item: &ItemUse, module_level: bool) {
        if self.disabled {
            return;
        }
        if test_only(&item.attrs) {
            self.test_spans.push(item.span().byte_range());
            return;
        }
        let external = item.leading_colon.is_some();
        let span = item.span();
        use_paths(&item.tree, &mut Vec::new(), &mut |path, binding| {
            self.record_path(path, external, span);
            if module_level && self.scope.depth == 0 && !external {
                match self.root_path(path) {
                    Some([provider, glob]) if glob == "*" => {
                        self.scan.root_globs.insert(unraw(provider).to_owned());
                    }
                    Some([target, ..]) => {
                        if let Some(name) = binding.filter(|name| *name != "_") {
                            self.scan
                                .root_imports
                                .entry(unraw(name).to_owned())
                                .or_default()
                                .insert(unraw(target).to_owned());
                        }
                    }
                    _ => {}
                }
            } else if module_level && self.scope.depth == 1 && visible_from_parent(&item.vis) {
                if let Some(name) = binding.filter(|name| *name != "_") {
                    self.export_name(name);
                }
            }
        });
    }

    fn record_path(&mut self, path: &[String], external: bool, span: Span) {
        if !external {
            if let Some(target) = self.root_path(path).and_then(|path| path.first()) {
                self.record(unraw(target), span, false);
            }
        }
        if let Some((name, rest)) = path.split_first().filter(|(name, _)| {
            workspace_crate(name) && (external || !self.scope.crate_aliases.contains(name.as_str()))
        }) {
            let target = match rest.first() {
                Some(module) => format!("{name}::{module}"),
                None => name.clone(),
            };
            self.scan
                .graph
                .workspace_edges
                .entry(self.scope.owner.clone())
                .or_default()
                .entry(target)
                .or_insert_with(|| format!("{}:{}", self.rel, span.start().line));
        }
    }

    fn visit_cfg_scope(&mut self, span: Span, visit: impl FnOnce(&mut Self)) {
        if self.disabled {
            return;
        }
        let previous_span = std::mem::replace(&mut self.span, span);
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
                    Meta::List(call) => self.visit_expression_arguments(call.tokens),
                    Meta::Path(_) => {}
                }
            }
        }
    }

    fn visit_expression_arguments(&mut self, tokens: TokenStream) {
        if let Ok(args) = Punctuated::<Expr, Token![,]>::parse_terminated.parse2(tokens) {
            for arg in &args {
                self.visit_expr(arg);
            }
        }
    }

    fn record(&mut self, target: &str, span: Span, bare_name: bool) {
        self.scan.references.push(Reference {
            owner: self.scope.owner.clone(),
            target: target.into(),
            location: format!("{}:{}", self.rel, span.start().line),
            bare_name,
        });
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
        let outer = self.scope.crate_aliases.clone();
        self.scope
            .crate_aliases
            .extend(namespace_aliases(block.stmts.iter().filter_map(
                |stmt| match stmt {
                    syn::Stmt::Item(item) => Some(item),
                    _ => None,
                },
            )));
        visit::visit_block(self, block);
        self.scope.crate_aliases = outer;
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if !self.disabled && !test_only(&item.attrs) {
            self.record_path(&[item.ident.to_string()], true, item.span());
        } else if !self.disabled {
            self.test_spans.push(item.span().byte_range());
        }
    }

    fn visit_item_mod(&mut self, module: &'ast ItemMod) {
        self.visit_module(module, false);
    }

    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        self.visit_import(item, false);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if self.disabled {
            return;
        }
        self.visit_path(&node.path);
        let name = node.path.segments.last().unwrap().ident.to_string();
        // Inspect only known argument grammars. Opaque macros (including stringify!)
        // and dependencies generated during macro expansion need compiler resolution.
        match name.as_str() {
            "assert" | "assert_eq" | "assert_ne" | "debug_assert" | "debug_assert_eq"
            | "debug_assert_ne" | "dbg" | "eprint" | "eprintln" | "format" | "format_args"
            | "panic" | "params" | "print" | "println" | "unreachable" | "write" | "writeln" => {
                self.visit_expression_arguments(node.tokens.clone());
            }
            "matches" => {
                if let Ok((value, pattern, guard)) = matching_arguments.parse2(node.tokens.clone())
                {
                    self.visit_expr(&value);
                    self.visit_pat(&pattern);
                    if let Some(guard) = &guard {
                        self.visit_expr(guard);
                    }
                }
            }
            "json" => {
                let parse = |input: ParseStream<'_>| {
                    let mut expressions = Vec::new();
                    json_expressions(input, &mut expressions)?;
                    Ok(expressions)
                };
                if let Ok(expressions) = parse.parse2(node.tokens.clone()) {
                    for expression in &expressions {
                        self.visit_expr(expression);
                    }
                }
            }
            "vec" => {
                let mut group = Group::new(Delimiter::Bracket, node.tokens.clone());
                group.set_span(node.span());
                if let Ok(array) = syn::parse2::<Expr>(TokenTree::Group(group).into()) {
                    self.visit_expr(&array);
                }
            }
            "value_parser" => {
                if let Ok(ty) = syn::parse2::<syn::Type>(node.tokens.clone()) {
                    self.visit_type(&ty);
                }
            }
            _ => {}
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if self.disabled {
            return;
        }
        if path.segments.len() > 1 || path.leading_colon.is_some() {
            let segments: Vec<_> = path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            self.record_path(&segments, path.leading_colon.is_some(), path.span());
        } else if self.scope.depth == 0 {
            let name = path.segments.first().unwrap().ident.to_string();
            self.record(unraw(&name), path.span(), true);
        }
        visit::visit_path(self, path);
    }
}
