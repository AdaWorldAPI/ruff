//! Which names a scope binds, and which of them its nested functions read.

use std::collections::BTreeSet;

use ruff_python_ast::visitor::{Visitor, walk_except_handler, walk_expr, walk_pattern, walk_stmt};
use ruff_python_ast::{Comprehension, ExceptHandler, Expr, ExprContext, Parameters, Pattern, Stmt};

type Names = BTreeSet<String>;

#[derive(Debug, Default)]
pub(crate) struct Scope {
    pub bound: Names,
    used: Names,
    /// Names nested functions take from outside themselves.
    pub captured: Names,
    nonlocal: Names,
    /// What an assignment expression binds. In a comprehension that is a name
    /// of the function around it.
    named: Names,
    pub yields: bool,
    /// How many statements are around what is looked at.
    depth: usize,
    /// What only the imports of a function bind, by qualified base and name:
    /// the level, the module and the name there.
    pub imports: std::collections::BTreeMap<String, (u32, Option<String>, String)>,
    /// How often the rest of its block reads what an import within another
    /// statement binds.
    within: std::collections::BTreeMap<String, usize>,
}

impl Scope {
    pub(crate) fn function(parameters: &Parameters, body: &[Stmt]) -> Self {
        let mut scope = Self::default();
        scope.parameters(parameters);
        for stmt in body {
            scope.visit_stmt(stmt);
        }
        // Where only the rest of its block reads what such an import binds, no
        // read is without it. Elsewhere it is for the run to say.
        let within = std::mem::take(&mut scope.within);
        if !within.is_empty() {
            let mut all = Reads::default();
            all.visit_body(body);
            let elsewhere = within.into_iter().filter(|(name, n)| all.of(name) != *n);
            scope.bound.extend(elsewhere.map(|(name, _)| name));
        }
        scope.settle();
        let bound = std::mem::take(&mut scope.imports);
        scope.imports = bound
            .into_iter()
            .filter(|(name, _)| !scope.bound.contains(name) && !scope.nonlocal.contains(name))
            .collect();
        scope
    }

    /// What one statement of a class body binds.
    pub(crate) fn statement(stmt: &Stmt) -> Self {
        let mut scope = Self::default();
        scope.visit_stmt(stmt);
        scope
            .bound
            .extend(std::mem::take(&mut scope.within).into_keys());
        scope.settle();
        scope
    }

    pub(crate) fn binds(&self, name: &str) -> bool {
        self.bound.contains(name)
    }

    pub(crate) fn lambda(parameters: Option<&Parameters>, body: &Expr) -> Self {
        let mut scope = Self::default();
        if let Some(parameters) = parameters {
            scope.parameters(parameters);
        }
        scope.visit_expr(body);
        scope.settle();
        scope
    }

    /// The scope of a comprehension: everything but its first iterable.
    pub(crate) fn comprehension(elements: &[&Expr], generators: &[Comprehension]) -> Self {
        let mut scope = Self::default();
        for (i, g) in generators.iter().enumerate() {
            if i > 0 {
                scope.visit_expr(&g.iter);
            }
            scope.visit_expr(&g.target);
            g.ifs.iter().for_each(|e| scope.visit_expr(e));
        }
        for e in elements {
            scope.visit_expr(e);
        }
        scope
    }

    fn parameters(&mut self, parameters: &Parameters) {
        for p in parameters {
            self.bound.insert(p.name().to_string());
        }
    }

    fn settle(&mut self) {
        self.bound.append(&mut self.named);
        for name in &self.nonlocal {
            self.bound.remove(name);
            self.used.insert(name.clone());
        }
    }

    /// Names this scope takes from outside itself.
    pub(crate) fn free(&self) -> Names {
        self.used
            .union(&self.captured)
            .filter(|n| !self.bound.contains(*n) && !self.imports.contains_key(*n))
            .cloned()
            .collect()
    }

    fn nested(&mut self, inner: &Self) {
        self.captured.extend(inner.free());
    }

    fn inline(&mut self, inner: &Self) {
        self.named.extend(inner.named.iter().cloned());
        self.used
            .extend(inner.used.difference(&inner.bound).cloned());
        self.captured
            .extend(inner.captured.difference(&inner.bound).cloned());
    }
}

/// How often statements read each name, those of functions within them too.
#[derive(Default)]
struct Reads<'a>(std::collections::HashMap<&'a str, usize>);

impl Reads<'_> {
    fn of(&self, name: &str) -> usize {
        self.0.get(name).copied().unwrap_or_default()
    }
}

impl<'a> Visitor<'a> for Reads<'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Name(n) = expr
            && n.ctx == ExprContext::Load
        {
            *self.0.entry(n.id.as_str()).or_default() += 1;
        }
        walk_expr(self, expr);
    }
}

impl<'a> Visitor<'a> for Scope {
    fn visit_body(&mut self, body: &'a [Stmt]) {
        if body.iter().any(Stmt::is_import_from_stmt) {
            // From the end, for what counts is what comes after each.
            let mut after = Reads::default();
            for stmt in body.iter().rev() {
                if let Stmt::ImportFrom(from) = stmt {
                    for alias in &from.names {
                        let local = alias.asname.as_ref().unwrap_or(&alias.name);
                        self.within.insert(local.to_string(), after.of(local));
                    }
                }
                after.visit_stmt(stmt);
            }
        }
        for stmt in body {
            self.visit_stmt(stmt);
        }
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        self.depth += 1;
        match stmt {
            Stmt::FunctionDef(f) => {
                self.bound.insert(f.name.to_string());
                for p in f.parameters.iter_non_variadic_params() {
                    if let Some(default) = p.default() {
                        self.visit_expr(default);
                    }
                }
                self.nested(&Self::function(&f.parameters, &f.body));
            }
            // What the body of a class imports is not read by its methods.
            Stmt::ClassDef(_) => {
                let around = std::mem::take(&mut self.within);
                walk_stmt(self, stmt);
                let own = std::mem::replace(&mut self.within, around);
                self.bound.extend(own.into_keys());
            }
            Stmt::ImportFrom(from) => {
                for alias in &from.names {
                    let local = alias.asname.as_ref().unwrap_or(&alias.name).to_string();
                    let module = from.module.as_ref().map(ToString::to_string);
                    let own = (from.level, module, alias.name.to_string());
                    // Two imports of one name and one after a use of the name
                    // leave it to the run.
                    let used = self.used.contains(&local) || self.captured.contains(&local);
                    let again = self.imports.insert(local.clone(), own).is_some();
                    if used || again || self.depth > 1 && !self.within.contains_key(&local) {
                        self.bound.insert(local);
                    }
                }
            }
            Stmt::Nonlocal(n) => self
                .nonlocal
                .extend(n.names.iter().map(ToString::to_string)),
            stmt => walk_stmt(self, stmt),
        }
        self.depth -= 1;
    }

    fn visit_except_handler(&mut self, handler: &'a ExceptHandler) {
        let ExceptHandler::ExceptHandler(h) = handler;
        self.bound.extend(h.name.iter().map(ToString::to_string));
        walk_except_handler(self, handler);
    }

    fn visit_pattern(&mut self, pattern: &'a Pattern) {
        let name = match pattern {
            Pattern::MatchAs(p) => p.name.as_ref(),
            Pattern::MatchStar(p) => p.name.as_ref(),
            Pattern::MatchMapping(p) => p.rest.as_ref(),
            _ => None,
        };
        self.bound.extend(name.map(ToString::to_string));
        walk_pattern(self, pattern);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(n) => {
                let names = match n.ctx {
                    ExprContext::Load => &mut self.used,
                    _ => &mut self.bound,
                };
                names.insert(n.id.to_string());
            }
            Expr::Named(n) => {
                if let Expr::Name(target) = &*n.target {
                    self.named.insert(target.id.to_string());
                }
                self.visit_expr(&n.value);
            }
            Expr::Lambda(l) => {
                // Its defaults are evaluated here, where it is made.
                let parameters = l.parameters.iter();
                for p in parameters.flat_map(|all| all.iter_non_variadic_params()) {
                    if let Some(default) = p.default() {
                        self.visit_expr(default);
                    }
                }
                let inner = Self::lambda(l.parameters.as_deref(), &l.body);
                self.nested(&inner);
            }
            Expr::ListComp(c) => self.comp(&[&c.elt], &c.generators),
            Expr::SetComp(c) => self.comp(&[&c.elt], &c.generators),
            Expr::Generator(c) => self.comp(&[&c.elt], &c.generators),
            Expr::DictComp(c) => {
                let mut elements: Vec<&Expr> = c.key.as_deref().into_iter().collect();
                elements.push(&c.value);
                self.comp(&elements, &c.generators);
            }
            Expr::Yield(_) | Expr::YieldFrom(_) => {
                self.yields = true;
                walk_expr(self, expr);
            }
            expr => walk_expr(self, expr),
        }
    }
}

impl Scope {
    fn comp(&mut self, elements: &[&Expr], generators: &[Comprehension]) {
        if let Some(first) = generators.first() {
            self.visit_expr(&first.iter);
        }
        let inner = Self::comprehension(elements, generators);
        self.inline(&inner);
    }
}
