use super::ROOT;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Symbol {
    Module(usize),
    Item(String),
}

enum Binding {
    Declared(Symbol),
    Imported(Vec<String>),
}

struct Namespace {
    name: String,
    module: usize,
    parent: Option<usize>,
    names: BTreeMap<String, Vec<(bool, Binding)>>,
    globs: Vec<(bool, Vec<String>)>,
}

// Module declarations, imports and references are collected before resolution, so
// declaration order and the physical layout of #[path] modules do not affect edges.
#[derive(Default)]
pub(super) struct Names(Vec<Namespace>);

impl Names {
    pub(super) fn new_module(&mut self, parent: Option<usize>, name: &str) -> usize {
        let id = self.0.len();
        let full_name = match parent.map(|id| self.module_name(id)) {
            Some(prefix) if prefix != ROOT => format!("{prefix}::{name}"),
            _ => name.to_owned(),
        };
        self.0.push(Namespace {
            name: full_name,
            module: id,
            parent,
            names: BTreeMap::new(),
            globs: Vec::new(),
        });
        id
    }

    pub(super) fn new_block(&mut self, parent: usize) -> usize {
        let id = self.0.len();
        self.0.push(Namespace {
            name: self.module_name(parent).to_owned(),
            module: self.0[parent].module,
            parent: Some(parent),
            names: BTreeMap::new(),
            globs: Vec::new(),
        });
        id
    }

    pub(super) fn module_name(&self, scope: usize) -> &str {
        &self.0[scope].name
    }

    pub(super) fn declare_module(&mut self, scope: usize, name: &str, id: usize, public: bool) {
        self.bind(scope, name, public, Binding::Declared(Symbol::Module(id)));
    }

    pub(super) fn declare_item(&mut self, scope: usize, name: &str, owner: &str, public: bool) {
        self.bind(
            scope,
            name,
            public,
            Binding::Declared(Symbol::Item(owner.into())),
        );
    }

    pub(super) fn import(
        &mut self,
        scope: usize,
        name: Option<&str>,
        path: Vec<String>,
        public: bool,
    ) {
        if let Some(name) = name {
            if name != "_" {
                self.bind(scope, name, public, Binding::Imported(path));
            }
        } else if let Some((glob, provider)) = path.split_last() {
            assert_eq!(glob, "*");
            self.0[scope].globs.push((public, provider.to_vec()));
        }
    }

    fn bind(&mut self, scope: usize, name: &str, public: bool, binding: Binding) {
        self.0[scope]
            .names
            .entry(name.to_owned())
            .or_default()
            .push((public, binding));
    }

    // A block inherits imports from its parent. An inner module starts a new namespace.
    pub(super) fn renamed_imports(&self, mut scope: usize, name: &str) -> Vec<String> {
        let bindings = loop {
            let ns = &self.0[scope];
            if let Some(bindings) = ns.names.get(name) {
                break Some(bindings);
            }
            if scope == ns.module {
                break None;
            }
            scope = ns.parent.unwrap();
        };
        let mut imports = Vec::new();
        for (_, binding) in bindings.into_iter().flatten() {
            let Binding::Imported(path) = binding else {
                continue;
            };
            let Some((original, provider)) = path.split_last().filter(|(ty, _)| *ty != name) else {
                continue;
            };
            let before = imports.len();
            for symbol in self.resolve(scope, provider, &mut BTreeSet::new(), None) {
                if let Symbol::Module(id) = symbol {
                    imports.push(match self.module_name(id) {
                        ROOT => format!("crate::{original}"),
                        module => format!("crate::{module}::{original}"),
                    });
                }
            }
            if imports.len() == before {
                imports.push(path.join("::").trim_start_matches(':').to_owned());
            }
        }
        imports
    }

    pub(super) fn owners(
        &self,
        scope: usize,
        path: &[String],
        bare_value: bool,
    ) -> BTreeSet<String> {
        let mut owners = BTreeSet::new();
        let symbols = self.resolve(scope, path, &mut BTreeSet::new(), Some(&mut owners));
        owners.extend(symbols.into_iter().filter_map(|symbol| match symbol {
            Symbol::Module(id) if id != 0 && !bare_value => Some(self.module_name(id).into()),
            Symbol::Item(owner) => Some(owner),
            _ => None,
        }));
        owners
    }

    fn resolve(
        &self,
        scope: usize,
        path: &[String],
        seen: &mut BTreeSet<(usize, String)>,
        mut written_owners: Option<&mut BTreeSet<String>>,
    ) -> BTreeSet<Symbol> {
        let mut base = scope;
        let mut segments = path;
        match segments.first().map(String::as_str) {
            Some("crate") => {
                base = 0;
                segments = &segments[1..];
            }
            Some("self") => {
                base = self.0[scope].module;
                segments = &segments[1..];
            }
            Some("super") => {
                base = self.0[scope].module;
                while segments.first().is_some_and(|name| name == "super") {
                    let Some(parent) = self.0[base].parent else {
                        return BTreeSet::new();
                    };
                    base = self.0[parent].module;
                    segments = &segments[1..];
                }
            }
            Some("::") => return BTreeSet::new(), // External prelude in Rust 2021.
            _ => {}
        }
        let mut targets = BTreeSet::from([Symbol::Module(base)]);
        let anchored = segments.len() != path.len();
        for (index, name) in segments.iter().take_while(|name| *name != "*").enumerate() {
            targets = targets
                .into_iter()
                .flat_map(|symbol| match symbol {
                    Symbol::Module(id) => {
                        if let Some(owners) = written_owners
                            .as_deref_mut()
                            .filter(|_| id != 0 && (anchored || index > 0))
                        {
                            // Traversing a declared child is navigation. Reading an item
                            // or re-export from this module couples the caller to its API.
                            let child_module = self.0[id].names.get(name).is_some_and(|bindings| {
                                bindings
                                    .iter()
                                    .all(|(_, b)| matches!(b, Binding::Declared(Symbol::Module(_))))
                            });
                            if !child_module {
                                owners.insert(self.module_name(id).into());
                            }
                        }
                        self.lookup(id, name, scope, seen)
                    }
                    item => BTreeSet::from([item]), // An associated item belongs to its type.
                })
                .collect();
        }
        targets
    }

    fn lookup(
        &self,
        id: usize,
        name: &str,
        from: usize,
        seen: &mut BTreeSet<(usize, String)>,
    ) -> BTreeSet<Symbol> {
        let key = (id, name.to_owned());
        if !seen.insert(key.clone()) {
            return BTreeSet::new();
        }
        let ns = &self.0[id];
        let from_module = self.module_name(from);
        let child = ns.name == ROOT
            || from_module == ns.name
            || from_module
                .strip_prefix(&ns.name)
                .is_some_and(|tail| tail.starts_with("::"));
        let mut targets = BTreeSet::new();
        if let Some(bindings) = ns.names.get(name) {
            for (_, binding) in bindings.iter().filter(|(public, _)| *public || child) {
                match binding {
                    Binding::Declared(symbol) => {
                        targets.insert(symbol.clone());
                    }
                    Binding::Imported(path) => targets.extend(self.resolve(id, path, seen, None)),
                }
            }
        } else {
            for (_, path) in ns.globs.iter().filter(|(public, _)| *public || child) {
                for provider in self.resolve(id, path, seen, None) {
                    if let Symbol::Module(module) = provider {
                        targets.extend(self.lookup(module, name, id, seen));
                    }
                }
            }
            if targets.is_empty() && id != ns.module {
                targets.extend(self.lookup(ns.parent.unwrap(), name, from, seen));
            }
        }
        seen.remove(&key);
        targets
    }
}
