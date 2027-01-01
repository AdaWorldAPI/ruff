//! The slice as parsed: modules, their imports and functions, and the methods
//! of each model in override order.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use ruff_python_ast::visitor::{Visitor, walk_except_handler, walk_expr, walk_stmt};
use ruff_python_ast::{
    Comprehension, Decorator, ExceptHandler, Expr, ExprContext, Keyword, ModModule, Stmt,
    StmtClassDef, StmtFunctionDef,
};
use ruff_python_parser::parse_module;
use ruff_python_polyfill::call::GETTER;
use ruff_python_polyfill::{Bind, Root, recordset};
use ruff_source_file::LineIndex;
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::config::{Base, Boundary, Config, Decorator as DecoratorKind, is_method};
use crate::names::Scope;

pub struct Module {
    pub name: String,
    pub path: String,
    pub text: String,
    lines: LineIndex,
    ast: ModModule,
    /// Local name to qualified name.
    pub imports: BTreeMap<String, String>,
    /// How often each module-level name is bound, wherever that happens.
    bindings: BTreeMap<String, usize>,
}

/// A statement of a module that does something when it is imported.
#[derive(Clone, Copy)]
pub enum AtImport<'a> {
    /// A function goes through its decorators.
    Decorates(&'a StmtFunctionDef),
    /// An expression whose value nobody keeps.
    Evaluates(&'a Expr),
}

/// The statements of a body, and those in its `if`, `try` and `with`.
fn reached(body: &[Stmt]) -> Vec<&Stmt> {
    let mut out = Vec::new();
    for stmt in body {
        let blocks: Vec<&[Stmt]> = match stmt {
            Stmt::If(i) => {
                let clauses = i.elif_else_clauses.iter().map(|c| &*c.body);
                std::iter::once(&*i.body).chain(clauses).collect()
            }
            Stmt::Try(t) => {
                let handlers = t.handlers.iter().map(|handler| {
                    let ExceptHandler::ExceptHandler(h) = handler;
                    &*h.body
                });
                [&*t.body, &*t.orelse, &*t.finalbody]
                    .into_iter()
                    .chain(handlers)
                    .collect()
            }
            Stmt::With(w) => vec![&*w.body],
            _ => {
                out.push(stmt);
                continue;
            }
        };
        out.extend(blocks.into_iter().flat_map(reached));
    }
    out
}

impl Module {
    pub fn new(name: &str, path: &str, text: String) -> Result<Self> {
        let parsed = parse_module(&text).with_context(|| format!("{path} does not parse"))?;
        let mut module = Self {
            name: name.to_owned(),
            path: path.to_owned(),
            lines: LineIndex::from_source_text(&text),
            text,
            ast: parsed.into_syntax(),
            imports: BTreeMap::new(),
            bindings: BTreeMap::new(),
        };
        module.bindings = bindings(&module.ast.body);
        let mut imports = BTreeMap::new();
        for stmt in &module.ast.body {
            match stmt {
                Stmt::Import(import) => {
                    for alias in &import.names {
                        // `import a.b` binds `a`; `import a.b as c` binds `a.b`.
                        let (local, qualified) = match &alias.asname {
                            Some(asname) => (asname.as_str(), alias.name.as_str()),
                            None => {
                                let root = alias.name.split('.').next().unwrap_or_default();
                                (root, root)
                            }
                        };
                        imports.insert(local.to_owned(), qualified.to_owned());
                    }
                }
                Stmt::ImportFrom(from) => {
                    let base = module.import_base(
                        from.level,
                        from.module
                            .as_ref()
                            .map(ruff_python_ast::Identifier::as_str),
                    );
                    for alias in &from.names {
                        let local = alias.asname.as_ref().unwrap_or(&alias.name);
                        imports.insert(local.to_string(), format!("{base}.{}", alias.name));
                    }
                }
                _ => {}
            }
        }
        // A name something else binds too (a fallback for a failed import, say)
        // has no meaning that is known here.
        imports.retain(|name, _| module.bindings.get(name) == Some(&1));
        module.imports = imports;
        Ok(module)
    }

    pub(crate) fn import_base(&self, level: u32, module: Option<&str>) -> String {
        if level == 0 {
            return module.unwrap_or_default().to_owned();
        }
        let mut parts: Vec<&str> = self.name.split('.').collect();
        // A package's own `__init__.py` is where its relative imports start.
        let package = Path::new(&self.path).file_name() == Some(OsStr::new("__init__.py"));
        let up = (level as usize).saturating_sub(usize::from(package));
        parts.truncate(parts.len().saturating_sub(up));
        parts.extend(module);
        parts.join(".")
    }

    /// What the classes of this module put on the models they define or extend.
    pub fn members(&self) -> Vec<Member> {
        let mut out = Vec::new();
        for stmt in reached(&self.ast.body) {
            let Stmt::ClassDef(class) = stmt else {
                continue;
            };
            let models: Vec<String> = match class_string(&class.body, "_name") {
                Some(name) => vec![name],
                None => inherited(&class.body).into_iter().flatten().collect(),
            };
            for stmt in reached(&class.body) {
                let mut follows = false;
                let (name, is_field, hooks) = match stmt {
                    Stmt::FunctionDef(f) => {
                        let hooks = f.decorator_list.iter().filter_map(hook).collect();
                        (f.name.to_string(), false, hooks)
                    }
                    Stmt::Assign(a) => match (a.targets.as_slice(), &*a.value) {
                        ([Expr::Name(n)], Expr::Call(c)) if self.is_field(&c.func) => {
                            follows = is_kept_by_a_rule(c);
                            (n.id.to_string(), true, Vec::new())
                        }
                        _ => continue,
                    },
                    _ => continue,
                };
                out.extend(models.iter().map(|model| Member {
                    model: model.clone(),
                    name: name.clone(),
                    is_field,
                    follows,
                    hooks: hooks.clone(),
                    place: self.loc(stmt),
                }));
            }
        }
        out
    }

    /// `fields.Something`, by whatever name the module has it, or something of a
    /// part of that, as `fields_textual`.
    fn is_field(&self, func: &Expr) -> bool {
        let mut names = Vec::new();
        let mut at = func;
        while let Expr::Attribute(a) = at {
            names.push(a.attr.as_str());
            at = &a.value;
        }
        let Expr::Name(n) = at else { return false };
        let local = n.id.as_str();
        let qualified = self.imports.get(local).map_or(local, String::as_str);
        names.extend(qualified.rsplit('.'));
        let is_class = names[0].starts_with(char::is_uppercase);
        let fields = |module: &&str| *module == "fields" || module.starts_with("fields_");
        is_class && names.get(1).is_some_and(fields)
    }

    /// The qualified name that a dotted expression spells at module level.
    pub fn qualified(&self, e: &Expr) -> Option<String> {
        match e {
            Expr::Name(n) => {
                let name = n.id.as_str();
                Some(match self.imports.get(name) {
                    Some(imported) => imported.clone(),
                    None if self.binds(name) => format!("{}.{name}", self.name),
                    None => name.to_owned(),
                })
            }
            Expr::Attribute(a) => Some(format!("{}.{}", self.qualified(&a.value)?, a.attr)),
            // `Generic[T]`
            Expr::Subscript(s) => self.qualified(&s.value),
            _ => None,
        }
    }

    /// What a class that is no model has.
    fn plain(&self, config: &Config, module: usize, at: usize, class: &StmtClassDef) -> Plain {
        let short = class.name.as_str();
        let bases = class.bases().iter();
        let mut out = Plain {
            module,
            class: at,
            bases: bases
                .map(|base| self.qualified(base).unwrap_or_else(|| "?".into()))
                .collect(),
            members: BTreeMap::new(),
            rebound: BTreeSet::new(),
            items: Vec::new(),
            open: Vec::new(),
        };
        // Which class is abstract shows only where nobody can use it.
        let known = |k: &Keyword| self.qualified(&k.value).as_deref() == Some("abc.ABCMeta");
        if !class.keywords().iter().all(known) {
            out.bases.push("?".into());
        }
        let roots = |base: &String| {
            config
                .names(base)
                .filter_map(|n| root(&n))
                .collect::<Vec<_>>()
        };
        let roots: Vec<Root> = out.bases.iter().flat_map(roots).collect();
        let is_enum = roots
            .iter()
            .any(|r| matches!(r, Root::Enum | Root::IntEnum));
        let is_tuple = roots.contains(&Root::NamedTuple);
        let mut bound = BTreeSet::new();
        for (stmt_at, stmt) in class.body.iter().enumerate() {
            // A setter has the name of its property.
            let is_setter = stmt.as_function_def_stmt().is_some_and(|f| {
                let mut by = f.decorator_list.iter().map(|d| &d.expression);
                by.any(|by| matches!(by, Expr::Attribute(a) if a.attr.as_str() == "setter"))
            });
            // Within another statement it may be bound or not.
            let within = !matches!(
                stmt,
                Stmt::Assign(_) | Stmt::AnnAssign(_) | Stmt::FunctionDef(_)
            );
            for name in Scope::statement(stmt).bound {
                let name = mangled(short, &name);
                if !is_setter && !bound.insert(name.clone()) || within {
                    out.rebound.insert(name);
                }
            }
            let id = MethodId {
                module,
                class: at,
                stmt: stmt_at,
            };
            match stmt {
                Stmt::FunctionDef(f) => {
                    let name = mangled(short, &f.name);
                    match self.bind(config, f) {
                        Bound::Hidden => {}
                        Bound::As(bind) => {
                            let name = match bind {
                                Bind::Setter => format!("{name}{SETTER}"),
                                _ => name,
                            };
                            out.members.insert(name, PlainMember { id, bind });
                        }
                        Bound::Unknown => {
                            out.members.remove(&name);
                            out.open.push(name);
                        }
                    }
                }
                Stmt::Pass(_) => {}
                Stmt::Expr(e) if e.value.is_string_literal_expr() => {}
                Stmt::AnnAssign(a) if is_tuple && a.target.is_name_expr() => {
                    let Expr::Name(field) = &*a.target else {
                        continue;
                    };
                    let name = field.id.to_string();
                    out.items.push((name.clone(), None));
                    // What it has when it is not given.
                    if a.value.is_some() {
                        let bind = Bind::Value;
                        out.members.insert(name, PlainMember { id, bind });
                    }
                }
                Stmt::AnnAssign(a) if a.value.is_none() => {}
                stmt => match assigned(stmt) {
                    // Nothing asks for these.
                    Some(("__slots__" | "__class_getitem__" | "__abc_tpflags__", _)) => {}
                    // Another name of a function.
                    Some((name, Expr::Name(n)))
                        if let Some(own) = out.members.get(&mangled(short, &n.id))
                            && own.bind != Bind::Value =>
                    {
                        let (id, bind) = (own.id, own.bind);
                        let name = mangled(short, name);
                        out.members.insert(name, PlainMember { id, bind });
                    }
                    Some((name, value)) => {
                        let bind = match getter_of(value, self, &class.body[..stmt_at]) {
                            Some(_) => Bind::Property,
                            None => Bind::Value,
                        };
                        if is_enum && !name.starts_with('_') {
                            // `auto()` goes on from the greatest.
                            let numbers: Option<Vec<i64>> =
                                out.items.iter().map(|(_, n)| *n).collect();
                            let last = numbers.map(|n| n.into_iter().max().unwrap_or(0));
                            out.items
                                .push((name.to_owned(), self.enum_number(value, last)));
                        }
                        let name = mangled(short, name);
                        out.members.insert(name, PlainMember { id, bind });
                    }
                    None => {
                        for name in Scope::statement(stmt).bound {
                            let name = mangled(short, &name);
                            out.members.remove(&name);
                            out.open.push(name);
                        }
                    }
                },
            }
        }
        out
    }

    /// The number of a member of an enumeration after one with `last`.
    fn enum_number(&self, value: &Expr, last: Option<i64>) -> Option<i64> {
        match value {
            Expr::NumberLiteral(n) => n.value.as_int()?.as_i64(),
            Expr::Call(c) if self.qualified(&c.func).as_deref() == Some("enum.auto") => {
                last?.checked_add(1)
            }
            _ => None,
        }
    }

    /// How the decorators of a function in a class bind it.
    fn bind(&self, config: &Config, f: &StmtFunctionDef) -> Bound {
        let mut bind = if f.name.as_str() == "__new__" {
            Bind::Static
        } else {
            Bind::Method
        };
        for decorator in &f.decorator_list {
            if let Expr::Attribute(a) = &decorator.expression
                && matches!(&*a.value, Expr::Name(n) if n.id == f.name.id)
                && a.attr.as_str() == "setter"
            {
                bind = Bind::Setter;
                continue;
            }
            let Some(name) = self.qualified(&decorator.expression) else {
                return Bound::Unknown;
            };
            let own = |name: String| {
                if let Some(own) = config.decorators.get(&name) {
                    return Some(*own);
                }
                Some(match name.as_str() {
                    "property" => DecoratorKind::Property,
                    "functools.cached_property" => DecoratorKind::CachedProperty,
                    "typing.final" => DecoratorKind::Transparent,
                    _ => return None,
                })
            };
            bind = match config.names(&name).find_map(own) {
                Some(DecoratorKind::Property) => Bind::Property,
                Some(DecoratorKind::CachedProperty) => Bind::Cached,
                Some(DecoratorKind::ClassProperty) => Bind::ClassProperty,
                Some(DecoratorKind::Transparent) => continue,
                Some(DecoratorKind::Kept | DecoratorKind::Conditional) => return Bound::Unknown,
                None => match name.as_str() {
                    "staticmethod" => Bind::Static,
                    "classmethod" => Bind::Class,
                    "typing.overload" => return Bound::Hidden,
                    _ => return Bound::Unknown,
                },
            };
        }
        Bound::As(bind)
    }

    pub fn line(&self, at: TextSize) -> usize {
        self.lines.line_index(at).get()
    }

    pub fn loc(&self, node: &impl Ranged) -> String {
        format!("{}:{}", self.path, self.line(node.start()))
    }

    /// Whether the module binds the name, in any way.
    pub fn binds(&self, name: &str) -> bool {
        self.bindings.contains_key(name) || self.bindings.contains_key("*")
    }

    /// The function a module-level name ends up bound to: the last definition.
    pub fn function(&self, name: &str) -> Option<&StmtFunctionDef> {
        let mut defs = self.ast.body.iter().filter_map(|stmt| match stmt {
            Stmt::FunctionDef(f) if f.name.as_str() == name => Some(f),
            _ => None,
        });
        // Only when nothing else binds the name, such as `f = wrap(f)`.
        let count = defs.clone().count();
        defs.next_back()
            .filter(|_| self.bindings.get(name) == Some(&count))
    }

    /// What may be done when the module is imported, besides binding names, in
    /// source order.
    pub fn at_import(&self) -> impl Iterator<Item = AtImport<'_>> {
        self.ast.body.iter().filter_map(|stmt| match stmt {
            Stmt::FunctionDef(f) if !f.decorator_list.is_empty() => Some(AtImport::Decorates(f)),
            Stmt::Expr(e) if !e.value.is_literal_expr() => Some(AtImport::Evaluates(&e.value)),
            _ => None,
        })
    }

    /// The value of a module-level constant, when its assignment is the only
    /// thing that binds it.
    pub fn constant(&self, name: &str) -> Option<&Expr> {
        if self.bindings.get(name) != Some(&1) {
            return None;
        }
        let is_name = |e: &Expr| matches!(e, Expr::Name(n) if n.id.as_str() == name);
        self.ast.body.iter().find_map(|stmt| match stmt {
            Stmt::Assign(a) => match a.targets.as_slice() {
                [target] if is_name(target) => Some(&*a.value),
                _ => None,
            },
            Stmt::AnnAssign(a) if is_name(&a.target) => a.value.as_deref(),
            _ => None,
        })
    }
}

/// Counts what binds each name of a module. `from x import *` binds `*`.
#[derive(Default)]
struct Bindings {
    count: BTreeMap<String, usize>,
    /// The packages `import a.b` has bound.
    packages: BTreeSet<String>,
    /// Within a function, whose bindings are its own except for `global`.
    nested: bool,
}

fn bindings(body: &[Stmt]) -> BTreeMap<String, usize> {
    let mut found = Bindings::default();
    for stmt in body {
        found.visit_stmt(stmt);
    }
    found.count
}

impl Bindings {
    fn bind(&mut self, name: &str) {
        if !self.nested {
            *self.count.entry(name.to_owned()).or_default() += 1;
        }
    }

    fn within(&mut self, visit: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.nested, true);
        visit(self);
        self.nested = outer;
    }
}

impl<'a> Visitor<'a> for Bindings {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(f) => {
                self.bind(&f.name);
                self.within(|v| f.body.iter().for_each(|s| v.visit_stmt(s)));
            }
            Stmt::ClassDef(c) => {
                self.bind(&c.name);
                self.within(|v| c.body.iter().for_each(|s| v.visit_stmt(s)));
            }
            Stmt::Global(g) => {
                for name in &g.names {
                    *self.count.entry(name.to_string()).or_default() += 1;
                }
            }
            Stmt::Import(i) => {
                for alias in &i.names {
                    match &alias.asname {
                        Some(name) => self.bind(name),
                        // `import a.b` and `import a.c` bind the same `a`.
                        None => {
                            let root = alias.name.split('.').next().unwrap_or_default();
                            if !self.nested && self.packages.insert(root.to_owned()) {
                                self.bind(root);
                            }
                        }
                    }
                }
            }
            Stmt::ImportFrom(i) => {
                for alias in &i.names {
                    self.bind(alias.asname.as_ref().unwrap_or(&alias.name));
                }
            }
            stmt => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(n) if !matches!(n.ctx, ExprContext::Load) => self.bind(&n.id),
            // Their variables are their own.
            Expr::Lambda(_)
            | Expr::ListComp(_)
            | Expr::SetComp(_)
            | Expr::DictComp(_)
            | Expr::Generator(_) => self.within(|v| walk_expr(v, expr)),
            expr => walk_expr(self, expr),
        }
    }

    fn visit_except_handler(&mut self, handler: &'a ExceptHandler) {
        let ExceptHandler::ExceptHandler(h) = handler;
        if let Some(name) = &h.name {
            self.bind(name);
        }
        walk_except_handler(self, handler);
    }
}

/// One definition of a method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MethodId {
    pub module: usize,
    pub class: usize,
    stmt: usize,
}

/// A class attribute that the value of another takes: its name, and the model
/// and the place of its definition there.
pub type Taken<'a> = (&'a str, String, usize);

pub struct Slice {
    pub modules: Vec<Module>,
    /// `(model, method)` to its definitions, the overriding one last.
    pub methods: BTreeMap<(String, String), Vec<MethodId>>,
    /// A model to the others it inherits from; `None` for one that the source
    /// does not name with a string.
    pub parents: BTreeMap<String, Vec<Option<String>>>,
    /// The classes that are no models, by qualified name.
    pub classes: BTreeMap<String, Plain>,
    /// The model that every other has below what it names.
    pub base: Option<String>,
    /// The models that a class of the slice makes, and not only extends.
    made: BTreeSet<String>,
    /// The module of the class that makes each of them: the first, where
    /// several do.
    pub made_in: BTreeMap<String, usize>,
    /// What the class of that defines and records have from the runtime: the
    /// name and `path:line`.
    pub by_runtime: Vec<(String, String)>,
    /// What `[boundary.members]` leaves out: `class.member`, where the class and
    /// those that derive from it define it, and the reason.
    pub cut: Vec<(String, Vec<String>, String)>,
    /// Files that are only searched, with the layer each belongs to.
    intake: Vec<(String, Module)>,
}

/// The functions of a module and the methods of its classes, also below an `if`
/// or a `try`. What is local to a function is not among them.
#[derive(Default)]
struct Definitions<'a>(Vec<&'a StmtFunctionDef>);

impl<'a> Visitor<'a> for Definitions<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(f) => self.0.push(f),
            stmt => walk_stmt(self, stmt),
        }
    }
}

/// A method or a field that a class puts on a model.
#[derive(Debug, Clone)]
pub struct Member {
    pub model: String,
    pub name: String,
    pub is_field: bool,
    /// A field with a column that a method or another field decides.
    pub follows: bool,
    /// When the framework calls the method by itself: the names of its `api`
    /// decorators that say so.
    pub hooks: Vec<&'static str>,
    /// `path:line`.
    pub place: String,
}

/// `fields.Something(compute=..., store=True)`, or `related=`.
fn is_kept_by_a_rule(call: &ruff_python_ast::ExprCall) -> bool {
    let given = |name: &str| {
        let value = call.arguments.find_keyword(name).map(|k| &k.value);
        value.is_some_and(|v| {
            !v.is_none_literal_expr() && v.as_boolean_literal_expr().is_none_or(|b| b.value)
        })
    };
    given("store") && (given("compute") || given("related"))
}

/// `@api.constrains(...)` and the like: the framework calls such a method
/// without anybody naming it.
fn hook(decorator: &Decorator) -> Option<&'static str> {
    let Expr::Call(call) = &decorator.expression else {
        return None;
    };
    let Expr::Attribute(a) = &*call.func else {
        return None;
    };
    let is_api = matches!(&*a.value, Expr::Name(n) if n.id.as_str() == "api");
    ["constrains", "depends", "ondelete", "onchange"]
        .into_iter()
        .find(|hook| is_api && a.attr.as_str() == *hook)
}

/// Whether a value is one that nobody can change.
fn cannot_change(value: &Expr) -> bool {
    match value {
        Expr::Tuple(t) => t.elts.iter().all(cannot_change),
        Expr::BinOp(b) => cannot_change(&b.left) && cannot_change(&b.right),
        Expr::UnaryOp(u) => cannot_change(&u.operand),
        // Another attribute, which is looked at where it is taken.
        Expr::Name(_) => true,
        value => value.is_literal_expr(),
    }
}

/// The names that a value in the body of a class takes from there, and those
/// that a function or a comprehension in it uses, which sees no class.
#[derive(Default)]
struct ClassNames {
    read: BTreeSet<String>,
    nested: BTreeSet<String>,
    inside: usize,
    /// Whether it gives a name to a part of itself.
    binds: bool,
}

impl ClassNames {
    fn inside(&mut self, visit: impl FnOnce(&mut Self)) {
        self.inside += 1;
        visit(self);
        self.inside -= 1;
    }

    fn comprehension(&mut self, elements: &[&Expr], generators: &[Comprehension]) {
        let Some((first, others)) = generators.split_first() else {
            return;
        };
        // The first is made where the comprehension is.
        self.visit_expr(&first.iter);
        self.inside(|this| {
            first.ifs.iter().for_each(|e| this.visit_expr(e));
            for g in others {
                this.visit_comprehension(g);
            }
            for e in elements {
                this.visit_expr(e);
            }
        });
    }
}

impl<'a> Visitor<'a> for ClassNames {
    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(n) => {
                let names = match self.inside {
                    0 => &mut self.read,
                    _ => &mut self.nested,
                };
                names.insert(n.id.to_string());
            }
            Expr::Lambda(l) => {
                let parameters = l
                    .parameters
                    .iter()
                    .flat_map(|p| p.iter_non_variadic_params());
                for default in parameters.filter_map(|p| p.default()) {
                    self.visit_expr(default);
                }
                self.inside(|this| this.visit_expr(&l.body));
            }
            Expr::ListComp(c) => self.comprehension(&[&c.elt], &c.generators),
            Expr::SetComp(c) => self.comprehension(&[&c.elt], &c.generators),
            Expr::Generator(c) => self.comprehension(&[&c.elt], &c.generators),
            Expr::Named(n) => {
                self.binds = true;
                self.visit_expr(&n.value);
            }
            Expr::DictComp(c) => {
                let elements: Vec<&Expr> = c.key.iter().map(|k| &**k).chain([&*c.value]).collect();
                self.comprehension(&elements, &c.generators);
            }
            expr => walk_expr(self, expr),
        }
    }
}

/// The name and the value of a plain assignment.
/// The attribute that `property(attrgetter("name"))` reads of the object it
/// is asked for, when a class attribute is written so.
pub fn getter_of<'a>(value: &'a Expr, module: &Module, earlier: &[Stmt]) -> Option<&'a str> {
    // The name that a dotted callee starts with. One that is subscripted is
    // another thing than the name.
    fn start(callee: &Expr) -> Option<&str> {
        match callee {
            Expr::Name(n) => Some(n.id.as_str()),
            Expr::Attribute(a) => start(&a.value),
            _ => None,
        }
    }
    // By what the names mean in the module, not by how they are spelled, and
    // not where the class gave the name another meaning before.
    let one = |call: &'a Expr, names: &[&str]| -> Option<&'a Expr> {
        let Expr::Call(call) = call else {
            return None;
        };
        let name = start(&call.func)?;
        if earlier
            .iter()
            .any(|stmt| Scope::statement(stmt).binds(name))
        {
            return None;
        }
        // A module that is named has to be imported.
        if call.func.is_attribute_expr() && !module.imports.contains_key(name) {
            return None;
        }
        let named = module.qualified(&call.func);
        let named = named.is_some_and(|named| names.contains(&&*named));
        match (&*call.arguments.args, call.arguments.keywords.is_empty()) {
            ([only], true) if named => Some(only),
            _ => None,
        }
    };
    let read = one(value, &["property", "builtins.property"])?;
    match one(read, &["operator.attrgetter"])? {
        Expr::StringLiteral(name) if !name.value.to_str().contains('.') => {
            Some(name.value.to_str())
        }
        _ => None,
    }
}

fn assigned(stmt: &Stmt) -> Option<(&str, &Expr)> {
    match stmt {
        Stmt::AnnAssign(a) => match &*a.target {
            Expr::Name(n) => Some((n.id.as_str(), a.value.as_deref()?)),
            _ => None,
        },
        Stmt::Assign(a) => match a.targets.as_slice() {
            [Expr::Name(n)] => Some((n.id.as_str(), &a.value)),
            _ => None,
        },
        _ => None,
    }
}

/// The name in [`Slice::methods`] of what a statement of a class defines. What
/// is read and not called, a property or a class attribute that is no field,
/// ends in [`GETTER`].
fn defined(module: &Module, stmt: &Stmt) -> Option<String> {
    if let Stmt::FunctionDef(f) = stmt {
        let property =
            |d: &Decorator| matches!(&d.expression, Expr::Name(n) if n.id.as_str() == "property");
        let getter = if f.decorator_list.iter().any(property) {
            GETTER
        } else {
            ""
        };
        return Some(format!("{}{getter}", f.name));
    }
    let (name, value) = assigned(stmt)?;
    let field = matches!(value, Expr::Call(c) if module.is_field(&c.func));
    (!field).then(|| format!("{name}{GETTER}"))
}

/// How [`Plain::members`] names what assigning to a property calls.
pub const SETTER: &str = "@set";

/// What decorators make of a function in a class.
enum Bound {
    As(Bind),
    /// Only a type checker sees it.
    Hidden,
    /// Nothing here knows one of them.
    Unknown,
}

/// A class that is no model.
pub struct Plain {
    pub module: usize,
    /// The place of its statement in the module.
    class: usize,
    /// The names it derives from, each a class of the slice, a root of Python's
    /// or one that nothing here knows.
    pub bases: Vec<String>,
    /// By name, that of a setter with [`SETTER`].
    pub members: BTreeMap<String, PlainMember>,
    /// Those of them that its body binds more than once.
    pub rebound: BTreeSet<String>,
    /// The members of an enumeration, in the order of the source, each with its
    /// value where that is an integer; the fields of a `NamedTuple`.
    pub items: Vec<(String, Option<i64>)>,
    /// What its body defines in a way that is not followed.
    pub open: Vec<String>,
}

pub struct PlainMember {
    pub id: MethodId,
    pub bind: Bind,
}

/// The roots that a class may have, by the names Python gives them.
pub fn root(base: &str) -> Option<Root> {
    Some(match base {
        "object" | "typing.Generic" | "typing.Protocol" | "abc.ABC" => Root::Object,
        "enum.Enum" => Root::Enum,
        "enum.IntEnum" => Root::IntEnum,
        "dict" => Root::Dict,
        "float" => Root::Float,
        "typing.NamedTuple" => Root::NamedTuple,
        _ => return None,
    })
}

/// `__name` in the body of `class`, as Python stores it.
pub fn mangled(class: &str, name: &str) -> String {
    let class = class.rsplit('.').next().unwrap_or(class);
    if name.starts_with("__") && !name.ends_with("__") {
        format!("_{}{name}", class.trim_start_matches('_'))
    } else {
        name.to_owned()
    }
}

/// A string literal assigned to `name` in a class body.
fn class_string(body: &[Stmt], name: &str) -> Option<String> {
    body.iter().find_map(|stmt| match stmt {
        Stmt::Assign(a) => match (a.targets.as_slice(), &*a.value) {
            ([Expr::Name(n)], Expr::StringLiteral(s)) if n.id.as_str() == name => {
                Some(s.value.to_str().to_owned())
            }
            _ => None,
        },
        _ => None,
    })
}

/// The models `_inherit` names in a class body, `None` for one that is not a
/// string.
fn inherited(body: &[Stmt]) -> Vec<Option<String>> {
    let one = |e: &Expr| match e {
        Expr::StringLiteral(s) => Some(s.value.to_str().to_owned()),
        _ => None,
    };
    let mut out = Vec::new();
    for stmt in body {
        let Stmt::Assign(a) = stmt else { continue };
        if !matches!(a.targets.as_slice(), [Expr::Name(n)] if n.id.as_str() == "_inherit") {
            continue;
        }
        match &*a.value {
            Expr::List(l) => out.extend(l.elts.iter().map(one)),
            Expr::Tuple(t) => out.extend(t.elts.iter().map(one)),
            e => out.push(one(e)),
        }
    }
    out
}

/// Who defines a method, among the models of a slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Definer {
    Model(String),
    Nobody,
    /// The source does not say what the model inherits from.
    Unknown,
}

/// What Odoo takes of the classes of a model itself, and of none that it inherits from.
const ITS_OWN: [&str; 5] = ["_name", "_description", "_inherit", "_table", "_log_access"];

/// Python's linear order of `own` and what it derives from: the line of each
/// parent, and last the parents themselves.
fn linear(own: &str, mut lines: Vec<Vec<String>>) -> Option<Vec<String>> {
    let mut out = vec![own.to_owned()];
    loop {
        lines.retain(|line| !line.is_empty());
        if lines.is_empty() {
            return Some(out);
        }
        // The first that comes after no other in any line.
        let next = lines
            .iter()
            .map(|line| &line[0])
            .find(|m| !lines.iter().any(|line| line[1..].contains(m)))?
            .clone();
        for line in &mut lines {
            line.retain(|m| *m != next);
        }
        out.push(next);
    }
}

impl Slice {
    /// Read the configured modules with `read`.
    pub fn load(config: &Config, read: &dyn Fn(&str) -> Result<String>) -> Result<Self> {
        let mut slice = Self {
            modules: Vec::new(),
            methods: BTreeMap::new(),
            parents: BTreeMap::new(),
            classes: BTreeMap::new(),
            base: config.slice.base.as_ref().map(|base| base.model.clone()),
            made: BTreeSet::new(),
            made_in: BTreeMap::new(),
            by_runtime: Vec::new(),
            cut: Vec::new(),
            intake: Vec::new(),
        };
        let mut base = config.slice.base.as_ref();
        let mut between = Vec::new();
        for (layer, paths) in &config.boundary.intake {
            for path in paths {
                let module = Module::new(path, path, read(path)?)?;
                slice.intake.push((layer.clone(), module));
            }
        }
        for spec in &config.slice.modules {
            if slice.modules.iter().any(|m| m.name == spec.name) {
                bail!("module {} is listed twice", spec.name);
            }
            let module = Module::new(&spec.name, &spec.path, read(&spec.place())?)?;
            let at = slice.modules.len();
            for (c, stmt) in module.ast.body.iter().enumerate() {
                let Stmt::ClassDef(class) = stmt else {
                    continue;
                };
                if let Some(of) =
                    base.take_if(|base| base.class == format!("{}.{}", spec.name, class.name))
                {
                    slice.load_base(config, of, &module, (at, c), class);
                    continue;
                }
                // `_name` names a model; `_inherit` alone extends one in place.
                let Some(model) = class_string(&class.body, "_name")
                    .or_else(|| class_string(&class.body, "_inherit"))
                else {
                    continue;
                };
                if !inherited(&class.body).contains(&Some(model.clone())) {
                    slice.made.insert(model.clone());
                    slice.made_in.entry(model.clone()).or_insert(at);
                }
                let known = slice.parents.entry(model.clone()).or_default();
                let mut others = inherited(&class.body);
                if let Some(own) = others
                    .iter()
                    .position(|other| other.as_ref() == Some(&model))
                {
                    let later = others.split_off(own + 1);
                    others.pop();
                    // Of two mentions the later counts: what the model has already
                    // stays where it is.
                    others.retain(|other| !known.contains(other));
                    // What is named before the model itself comes between its
                    // definitions.
                    for other in others.iter().flatten() {
                        between.push((model.clone(), other.clone(), (at, c)));
                    }
                    known.splice(0..0, others);
                    others = later;
                }
                for other in others {
                    known.retain(|known| *known != other);
                    known.push(other);
                }
                for (s, stmt) in class.body.iter().enumerate() {
                    if let Some(name) = defined(&module, stmt) {
                        let defs = slice.methods.entry((model.clone(), name)).or_default();
                        // Within one class a later definition replaces the
                        // earlier; `super()` never reaches that one.
                        if defs.last().is_some_and(|d| (d.module, d.class) == (at, c)) {
                            defs.pop();
                        }
                        defs.push(MethodId {
                            module: at,
                            class: c,
                            stmt: s,
                        });
                    }
                }
            }
            slice.modules.push(module);
        }
        if let Some(base) = base {
            bail!("no module has the class {} of [slice.base]", base.class);
        }
        slice.load_classes(config)?;
        // A definition that comes between two others of a model is as good as one
        // below all of them when they have nothing of one name. Nothing here can say
        // what comes of it otherwise.
        let unclear: Vec<_> = between
            .iter()
            .filter(|(model, other, place)| !slice.is_apart(model, other, *place))
            .collect();
        for (model, other, _) in unclear {
            for known in slice.parents.entry(model.clone()).or_default() {
                if known.as_ref() == Some(other) {
                    *known = None;
                }
            }
        }
        Ok(slice)
    }

    /// The methods of the class that every model derives from, without those
    /// that a record has from the boundary or from the runtime.
    fn load_base(
        &mut self,
        config: &Config,
        base: &Base,
        module: &Module,
        (at, c): (usize, usize),
        class: &StmtClassDef,
    ) {
        self.parents.entry(base.model.clone()).or_default();
        self.made.insert(base.model.clone());
        // What a class made from this one has another value of, as the module's
        // own for stored and for abstract models, is not known of any model.
        let others = module.ast.body.iter().filter_map(|stmt| match stmt {
            Stmt::ClassDef(other) if other.name != class.name => Some(&other.body),
            _ => None,
        });
        let others: BTreeSet<&str> = others
            .flatten()
            .filter_map(|stmt| Some(assigned(stmt)?.0))
            .collect();
        for (s, stmt) in class.body.iter().enumerate() {
            let own = match (stmt, assigned(stmt)) {
                (Stmt::FunctionDef(f), _) => f.name.as_str(),
                (_, Some((own, _))) if !others.contains(own) => own,
                _ => continue,
            };
            let special = own.starts_with("__") && own.ends_with("__");
            if special || recordset::NAMES.contains(&own) || recordset::ATTRIBUTES.contains(&own) {
                let name = format!("{}.{own}", base.class);
                // Its overloads come before it.
                self.by_runtime.retain(|(known, _)| *known != name);
                self.by_runtime.push((name, module.loc(stmt)));
                continue;
            }
            // What the host has below the slice. What `calls` cuts off stays, for
            // the reason that it needs.
            if config.boundary.base.iter().any(|name| name == own) {
                continue;
            }
            if let Some(name) = defined(module, stmt) {
                let id = MethodId {
                    module: at,
                    class: c,
                    stmt: s,
                };
                self.methods.insert((base.model.clone(), name), vec![id]);
            }
        }
    }

    pub fn def(&self, id: MethodId) -> Option<&StmtFunctionDef> {
        match self.modules[id.module].ast.body.get(id.class)? {
            // Of a class that is no model.
            Stmt::ClassDef(class) => match class.body.get(id.stmt)? {
                Stmt::FunctionDef(f) => Some(f),
                _ => None,
            },
            _ => None,
        }
    }

    /// The static method that a class of a model has, by the module and the name
    /// of the class: its model, and which definition it is. `None` where the
    /// name of the class or the one of the method is bound again later.
    pub fn static_method(&self, module: usize, class: &str, name: &str) -> Option<(&str, usize)> {
        let body = &self.modules[module].ast.body;
        let last = |body: &[Stmt], name: &str| {
            let binds = |stmt: &Stmt| match stmt {
                Stmt::ClassDef(class) => class.name.as_str() == name,
                stmt => Scope::statement(stmt).binds(name),
            };
            body.iter().rposition(binds)
        };
        let at = last(body, class)?;
        let Stmt::ClassDef(of) = &body[at] else {
            return None;
        };
        let own = last(&of.body, name)?;
        let mut named = self
            .methods
            .iter()
            .filter(|((_, method), _)| method == name);
        named.find_map(|((model, _), defs)| {
            let is_it = |id: &MethodId| {
                let is_static = |f: &StmtFunctionDef| {
                    let names = f.decorator_list.iter().map(|d| &d.expression);
                    let mut names = names.filter_map(|d| self.modules[module].qualified(d));
                    names.any(|name| name == "staticmethod")
                };
                (id.module, id.class, id.stmt) == (module, at, own)
                    && self.def(*id).is_some_and(is_static)
            };
            Some((&**model, defs.iter().rposition(is_it)?))
        })
    }

    /// Whether each model that has a method of this name has it for its class,
    /// so that the class can be asked for it as well as a record.
    pub fn is_of_the_class(&self, name: &str) -> bool {
        let of_class = |id: &MethodId| {
            let decorated = |f: &StmtFunctionDef| {
                let names = f.decorator_list.iter().map(|d| &d.expression);
                let mut names = names.filter_map(|d| self.modules[id.module].qualified(d));
                names.any(|name| matches!(name.as_str(), "staticmethod" | "classmethod"))
            };
            self.def(*id).is_some_and(decorated)
        };
        let named = self.methods.iter();
        let mut named = named
            .filter(|((_, method), _)| method == name)
            .flat_map(|(_, defs)| defs)
            .peekable();
        named.peek().is_some() && named.all(of_class)
    }

    pub fn range(&self, id: MethodId) -> TextRange {
        match self.modules[id.module].ast.body.get(id.class) {
            Some(Stmt::ClassDef(class)) => class.body[id.stmt].range(),
            _ => TextRange::default(),
        }
    }

    /// The statements of a class before the one that `id` names.
    pub fn class_before(&self, id: MethodId) -> &[Stmt] {
        match self.modules[id.module].ast.body.get(id.class) {
            Some(Stmt::ClassDef(class)) => &class.body[..id.stmt.min(class.body.len())],
            _ => &[],
        }
    }

    /// A class attribute: its value, and the class attributes before it that
    /// the value takes, each as its name and the definition of that. `None`
    /// for one whose names are bound in another way.
    pub fn class_value(&self, id: MethodId) -> Option<(&Expr, Vec<Taken<'_>>)> {
        let Stmt::ClassDef(class) = self.modules[id.module].ast.body.get(id.class)? else {
            return None;
        };
        let (_, value) = assigned(class.body.get(id.stmt)?)?;
        let mut names = ClassNames::default();
        names.visit_expr(value);
        if names.binds {
            return None;
        }
        let mut taken = Vec::new();
        for name in &names.read {
            let binds = |stmt: &&Stmt| Scope::statement(stmt).binds(name);
            let mut earlier = class.body[..id.stmt].iter().enumerate();
            let Some((at, stmt)) = earlier.rfind(|(_, stmt)| binds(stmt)) else {
                continue;
            };
            let (read, value) = assigned(stmt)?;
            let name = read;
            // Each is made when it is first read, which may be after a change
            // of the other.
            if !cannot_change(value) {
                return None;
            }
            // A function in the value would take the one of the module.
            if names.nested.contains(name) {
                return None;
            }
            let own = MethodId { stmt: at, ..id };
            let mut classes = self.classes.iter();
            if let Some((class, of)) =
                classes.find(|(_, c)| (c.module, c.class) == (id.module, id.class))
            {
                // The table has the last value of a name, not this one, and
                // none of what the host answers.
                let name = mangled(class, name);
                if of.rebound.contains(&name) || !of.members.contains_key(&name) {
                    return None;
                }
                taken.push((read, class.clone(), 0));
                continue;
            }
            let (model, nth) = self.methods.iter().find_map(|((model, _), defs)| {
                let nth = defs.iter().position(|def| *def == own)?;
                Some((model.clone(), nth))
            })?;
            taken.push((name, model, nth));
        }
        Some((value, taken))
    }

    /// The name of the class that a definition is in.
    pub fn class_name(&self, id: MethodId) -> Option<&str> {
        match self.modules[id.module].ast.body.get(id.class)? {
            Stmt::ClassDef(class) => Some(class.name.as_str()),
            _ => None,
        }
    }

    pub fn module(&self, name: &str) -> Option<usize> {
        self.modules.iter().position(|m| m.name == name)
    }

    /// A model and what it inherits from, in the order of Python's method
    /// resolution. `None` when the source does not say.
    pub fn lineage(&self, model: &str) -> Option<Vec<String>> {
        self.lineage_below(model, &mut Vec::new())
    }

    fn lineage_below(&self, model: &str, below: &mut Vec<String>) -> Option<Vec<String>> {
        if below.iter().any(|m| m == model) {
            return None;
        }
        let mut parents: Vec<String> = match self.parents.get(model) {
            Some(parents) => parents.iter().cloned().collect::<Option<_>>()?,
            None => Vec::new(),
        };
        if let Some(base) = &self.base
            && base != model
            && !parents.contains(base)
        {
            parents.push(base.clone());
        }
        below.push(model.to_owned());
        let mut lines: Vec<Vec<String>> = parents
            .iter()
            .map(|parent| self.lineage_below(parent, below))
            .collect::<Option<_>>()?;
        below.pop();
        lines.push(parents);
        linear(model, lines)
    }

    /// Whether nothing that `model` has from `other`, and from nothing else, has the
    /// name of one of its own definitions before this place. Those of a model that the
    /// slice did not see made are not all known.
    fn is_apart(&self, model: &str, other: &str, place: (usize, usize)) -> bool {
        let Some(theirs) = self.lineage(other).filter(|_| self.made.contains(model)) else {
            return false;
        };
        let mut rest = BTreeSet::new();
        for parent in self.parents[model].iter().flatten().filter(|m| *m != other) {
            let Some(lineage) = self.lineage(parent) else {
                return false;
            };
            rest.extend(lineage);
        }
        rest.extend(self.base.clone());
        let mut theirs = theirs.into_iter().filter(|m| !rest.contains(m));
        theirs.all(|m| {
            self.methods
                .keys()
                .filter(|(of, _)| *of == m)
                .all(|(_, name)| {
                    // A method and an attribute of one name hide each other.
                    let name = name.trim_end_matches(GETTER);
                    let mut own = [name.to_owned(), format!("{name}{GETTER}")]
                        .into_iter()
                        .filter_map(|name| self.methods.get(&(model.to_owned(), name)))
                        .flatten();
                    // Every class says these of itself alone.
                    ITS_OWN.contains(&name) || own.all(|def| (def.module, def.class) >= place)
                })
        })
    }

    /// The model whose definition of `method` a record of `model` has, after
    /// that of `after` if one is given.
    pub fn definer(&self, model: &str, method: &str, after: Option<&str>) -> Definer {
        let Some(lineage) = self.lineage(model) else {
            return Definer::Unknown;
        };
        let from = after.map_or(0, |after| {
            lineage
                .iter()
                .position(|m| m == after)
                .map_or(lineage.len(), |at| at + 1)
        });
        lineage[from..]
            .iter()
            .find(|m| {
                self.methods
                    .contains_key(&((*m).clone(), method.to_owned()))
            })
            .map_or(Definer::Nobody, |m| Definer::Model(m.clone()))
    }

    /// Whether a method and an attribute have one name and the other of the two
    /// is the one that a record of `model` has.
    pub fn is_shadowed(&self, model: &str, name: &str) -> bool {
        let other = match name.strip_suffix(GETTER) {
            Some(name) => name.to_owned(),
            None => format!("{name}{GETTER}"),
        };
        let Some(lineage) = self.lineage(model) else {
            return false;
        };
        let place = |name: &str| {
            lineage.iter().enumerate().find_map(|(at, m)| {
                let defs = self.methods.get(&(m.clone(), name.to_owned()))?;
                Some((std::cmp::Reverse(at), *defs.last()?))
            })
        };
        place(&other) > place(name)
    }

    /// Whether the class attribute `name` of the base says nothing of a model: its
    /// own class, which may have another value, is not in the slice.
    pub fn is_guess(&self, heir: &str, model: &str, name: &str) -> bool {
        self.base.as_deref() == Some(model)
            && !self.made.contains(heir)
            && self
                .methods
                .get(&(model.to_owned(), name.to_owned()))
                .and_then(|defs| self.def(*defs.last()?))
                .is_none()
    }

    /// The models of the slice that are `model` or inherit from it. One that
    /// nobody can read may.
    pub fn heirs(&self, model: &str) -> BTreeSet<String> {
        self.parents
            .keys()
            .filter(|heir| {
                self.lineage(heir)
                    .is_none_or(|l| l.iter().any(|m| m == model))
            })
            .cloned()
            .collect()
    }

    /// Where the slice defines a method of this name, or `model.method`, as
    /// `path:line`.
    pub fn places(&self, method: &str) -> Vec<String> {
        let own = self.methods.iter().filter(|((model, name), _)| {
            let name = name.trim_end_matches(GETTER);
            name == method || is_method(method, model, name)
        });
        let mut places: Vec<String> = own
            .flat_map(|(_, defs)| defs)
            .map(|id| self.modules[id.module].loc(&self.range(*id)))
            .collect();
        places.sort();
        places
    }

    /// The layers whose files define a function or a method of this name, and
    /// where they do.
    pub fn layers(&self, method: &str) -> (BTreeSet<&str>, Vec<String>) {
        let (mut layers, mut places) = (BTreeSet::new(), Vec::new());
        for (layer, module) in &self.intake {
            let mut defs = Definitions::default();
            defs.visit_body(&module.ast.body);
            for f in defs.0.iter().filter(|f| f.name.as_str() == method) {
                layers.insert(layer.as_str());
                places.push(module.loc(*f));
            }
        }
        (layers, places)
    }

    /// Where a file of the slice or of the intake defines a function or a class
    /// of this name at its top.
    pub fn defined(&self, name: &str) -> Vec<String> {
        let files = self.intake.iter().map(|(_, module)| module);
        let mut places = Vec::new();
        for module in self.modules.iter().chain(files) {
            for stmt in &module.ast.body {
                let own = match stmt {
                    Stmt::ClassDef(class) => &class.name,
                    Stmt::FunctionDef(f) => &f.name,
                    _ => continue,
                };
                if own.as_str() == name {
                    places.push(module.loc(stmt));
                }
            }
        }
        places.sort();
        places.dedup();
        places
    }

    fn has_function(&self, qualified: &str) -> bool {
        qualified.rsplit_once('.').is_some_and(|(module, name)| {
            let module = self.module(module);
            module.is_some_and(|m| self.modules[m].function(name).is_some())
        })
    }

    /// A method that the slice defines is only cut off by the boundary for a
    /// declared reason.
    pub fn check_boundary(&self, boundary: &Boundary) -> Result<()> {
        for (name, reason) in &boundary.instead {
            // It is a cell of the table that `report` writes.
            if reason.trim().is_empty() || reason.contains(char::is_control) {
                bail!("the reason of {name} in [boundary.instead] must be one line of text");
            }
            let function = boundary.functions.contains(name) && self.has_function(name);
            if !function && (!boundary.calls.contains(name) || self.places(name).is_empty()) {
                bail!("[boundary.instead] names {name}, which is no call that the slice defines");
            }
        }
        if let Some(call) = boundary
            .calls
            .iter()
            .find(|call| call.contains('.') && !boundary.instead.contains_key(*call))
        {
            bail!("[boundary] cuts {call} without a reason in [boundary.instead]");
        }
        if let Some(name) = boundary.base.iter().find(|n| boundary.calls.contains(n)) {
            bail!("{name} is both in [boundary] calls and in its base");
        }
        let own = |f: &&String| self.has_function(f) && !boundary.instead.contains_key(*f);
        if let Some(function) = boundary.functions.iter().find(own) {
            bail!("[boundary] cuts {function} without a reason in [boundary.instead]");
        }
        let undeclared: Vec<String> = boundary
            .calls
            .iter()
            .filter(|name| !boundary.instead.contains_key(*name))
            .filter_map(|name| Some(format!("{name} ({})", self.places(name).first()?)))
            .collect();
        if !undeclared.is_empty() {
            bail!(
                "[boundary] cuts off what the slice defines, without a reason in \
                 [boundary.instead]: {}",
                undeclared.join(", ")
            );
        }
        Ok(())
    }

    /// Read the declared classes of the modules.
    fn load_classes(&mut self, config: &Config) -> Result<()> {
        for wanted in &config.slice.classes {
            let (module, only) = match self.module(wanted) {
                Some(module) => (module, None),
                None => {
                    let parts = wanted.rsplit_once('.');
                    let found = parts.and_then(|(m, name)| Some((self.module(m)?, Some(name))));
                    found.with_context(|| format!("class {wanted} is in no module of the slice"))?
                }
            };
            let source = &self.modules[module];
            let mut found = Vec::new();
            for (at, stmt) in source.ast.body.iter().enumerate() {
                let Stmt::ClassDef(class) = stmt else {
                    continue;
                };
                let name = class.name.as_str();
                if only.is_some_and(|only| only != name) {
                    continue;
                }
                let is_model = ["_name", "_inherit"]
                    .iter()
                    .any(|n| class_string(&class.body, n).is_some());
                if is_model || source.bindings.get(name) != Some(&1) {
                    if only.is_some() {
                        bail!("{wanted} is a model or bound more than once");
                    }
                    continue;
                }
                found.push((
                    format!("{}.{name}", source.name),
                    source.plain(config, module, at, class),
                ));
            }
            if found.is_empty() {
                bail!("{wanted} has no class");
            }
            self.classes.extend(found);
        }
        let known: BTreeSet<String> = self.classes.keys().cloned().collect();
        for class in self.classes.values_mut() {
            for base in &mut class.bases {
                let found = config
                    .names(base)
                    .find(|n| known.contains(n) || root(n).is_some());
                *base = found.unwrap_or_else(|| std::mem::take(base));
            }
        }
        self.cut_members(&config.boundary)
    }

    /// Leave out what the host answers of the classes that are no models: a
    /// member of the class named, and of those that derive from it.
    fn cut_members(&mut self, boundary: &Boundary) -> Result<()> {
        // One may be left out of a class and of an heir of it by name.
        let mut gone = Vec::new();
        for (top, members) in &boundary.members {
            let heirs = self.classes.keys();
            let heirs = heirs.filter(|heir| self.plain_lineage(heir).0.contains(top));
            let heirs: Vec<String> = heirs.cloned().collect();
            for (member, reason) in members {
                let whole = format!("{top}.{member}");
                if reason.trim().is_empty() || reason.contains(char::is_control) {
                    bail!("the reason of {whole} in [boundary.members] must be one line of text");
                }
                let mut places = Vec::new();
                for heir in &heirs {
                    let class = &self.classes[heir];
                    for own in [member.clone(), format!("{member}{SETTER}")] {
                        if let Some(PlainMember { id, .. }) = class.members.get(&own) {
                            let module = &self.modules[id.module];
                            if let Some(Stmt::ClassDef(of)) = module.ast.body.get(id.class) {
                                places.push(module.loc(&of.body[id.stmt]));
                            }
                            gone.push((heir.clone(), member.clone(), own));
                        }
                    }
                }
                if places.is_empty() {
                    bail!("[boundary.members] names {whole}, which no class of the slice has");
                }
                places.sort();
                places.dedup();
                self.cut.push((whole, places, reason.clone()));
            }
        }
        for (class, member, own) in gone {
            if let Some(class) = self.classes.get_mut(&class)
                && class.members.remove(&own).is_some()
            {
                class.open.push(member);
            }
        }
        Ok(())
    }

    /// A class and those it derives from, in the order of Python's method
    /// resolution, and what it is made of besides them.
    pub fn plain_lineage(&self, class: &str) -> (Vec<String>, Root) {
        let mut root = Root::Object;
        match self.plain_below(class, &mut root, 0) {
            Some(line) => (line, root),
            None => (vec![class.to_owned()], Root::Unknown),
        }
    }

    fn plain_below(&self, class: &str, made_of: &mut Root, depth: usize) -> Option<Vec<String>> {
        // More steps than there are classes lead in a circle.
        let of = self
            .classes
            .get(class)
            .filter(|_| depth <= self.classes.len())?;
        let mut parents = Vec::new();
        for base in &of.bases {
            if self.classes.contains_key(base) {
                parents.push(base.clone());
                continue;
            }
            match root(base) {
                Some(Root::Object) => {}
                // Whatever else it has, one that nobody knows stays.
                Some(other) if *made_of != Root::Unknown => *made_of = other,
                Some(_) => {}
                None => *made_of = Root::Unknown,
            }
        }
        let mut lines = Vec::new();
        for parent in &parents {
            lines.push(self.plain_below(parent, made_of, depth + 1)?);
        }
        lines.push(parents);
        linear(class, lines)
    }

    /// The models that define `method`.
    pub fn models_with<'a>(&'a self, method: &'a str) -> impl Iterator<Item = &'a str> {
        self.methods
            .keys()
            .filter(move |(_, m)| m == method)
            .map(|(model, _)| model.as_str())
    }
}
