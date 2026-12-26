use super::{macro_args, ROOT};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};
use syn::{
    spanned::Spanned,
    visit::{self, Visit},
    BinOp, Expr, Item, Stmt,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Metrics {
    pub(super) statements: usize,
    pub(super) branches: usize,
    pub(super) nesting: usize,
}

type Modules = BTreeMap<String, Metrics>;

// 行号只用于定位。移动函数或补注释不改变模块基线。
#[derive(Default)]
pub(super) struct Measurement {
    pub(super) metrics: Metrics,
    pub(super) deepest: BTreeSet<(String, usize)>,
}

pub(super) fn measure(
    modules: &mut BTreeMap<String, Measurement>,
    owner: &str,
    file: &str,
    items: &[Item],
    excluded: &[Range<usize>],
) {
    modules.entry(owner.to_owned()).or_default();
    for item in items {
        if disabled(item, excluded) {
            continue;
        }
        if owner == ROOT {
            if let Item::Mod(module) = item {
                if let Some((_, contents)) = &module.content {
                    let name = module.ident.to_string();
                    measure(
                        modules,
                        name.trim_start_matches("r#"),
                        file,
                        contents,
                        excluded,
                    );
                    continue;
                }
            }
        }
        let measurement = modules.get_mut(owner).unwrap();
        Counter {
            file,
            metrics: &mut measurement.metrics,
            deepest: &mut measurement.deepest,
            excluded,
            depth: 0,
        }
        .visit_item(item);
    }
}

fn disabled(node: &impl Spanned, excluded: &[Range<usize>]) -> bool {
    if excluded.is_empty() {
        return false;
    }
    let span = node.span().byte_range();
    excluded
        .iter()
        .any(|test| test.start <= span.start && span.end <= test.end)
}

struct Counter<'a> {
    file: &'a str,
    deepest: &'a mut BTreeSet<(String, usize)>,
    metrics: &'a mut Metrics,
    excluded: &'a [Range<usize>],
    depth: usize,
}

impl<'ast> Visit<'ast> for Counter<'_> {
    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if !disabled(node, self.excluded) {
            macro_args::visit(self, node);
        }
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if disabled(stmt, self.excluded) {
            return;
        }
        self.metrics.statements += 1;
        if let Stmt::Local(local) = stmt {
            self.metrics.branches += usize::from(
                local
                    .init
                    .as_ref()
                    .is_some_and(|init| init.diverge.is_some()),
            );
        }
        visit::visit_stmt(self, stmt);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if !disabled(arm, self.excluded) {
            self.metrics.branches += 1 + usize::from(arm.guard.is_some());
            visit::visit_arm(self, arm);
        }
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if disabled(expr, self.excluded) {
            return;
        }
        let outer = self.depth;
        match expr {
            Expr::If(_) | Expr::While(_) | Expr::ForLoop(_) | Expr::Loop(_) => {
                self.metrics.branches += 1;
                self.depth += 1;
            }
            Expr::Match(_) => self.depth += 1,
            Expr::Try(_) => self.metrics.branches += 1,
            Expr::Binary(binary) if matches!(binary.op, BinOp::And(_) | BinOp::Or(_)) => {
                self.metrics.branches += 1;
            }
            _ => {}
        }
        if self.depth > outer && self.depth >= self.metrics.nesting {
            if self.depth > self.metrics.nesting {
                self.metrics.nesting = self.depth;
                self.deepest.clear();
            }
            self.deepest
                .insert((self.file.into(), expr.span().start().line));
        }
        visit::visit_expr(self, expr);
        self.depth = outer;
    }
}

pub(super) fn violations(baseline: &Modules, actual: &Modules) -> Vec<String> {
    let mut changes = Vec::new();
    for (owner, current) in actual {
        let Some(previous) = baseline.get(owner) else {
            changes.push(format!("{owner}: missing baseline"));
            continue;
        };
        for (metric, before, after) in [
            ("statements", previous.statements, current.statements),
            ("branches", previous.branches, current.branches),
            ("nesting", previous.nesting, current.nesting),
        ] {
            if after != before {
                changes.push(format!(
                    "{owner}: {metric} {before} -> {after} ({:+})",
                    after as i128 - before as i128
                ));
            }
        }
    }
    for owner in baseline.keys().filter(|owner| !actual.contains_key(*owner)) {
        changes.push(format!("{owner}: stale baseline"));
    }
    changes
}
