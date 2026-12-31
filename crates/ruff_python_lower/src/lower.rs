//! Python function bodies to Rust.
//!
//! Every expression becomes a Rust expression of type `rt::Value` that is
//! evaluated in Python's order, with `?` carrying a raised exception. A
//! construct outside the subset fails the whole function with its location, and
//! the function becomes a stub that raises `NotLoweredError`; nothing is
//! approximated.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

use ruff_python_ast::relocate::relocate_expr;
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{
    ArgOrKeyword, Arguments, CmpOp, Comprehension, ConversionFlag, ExceptHandlerExceptHandler,
    Expr, ExprCall, ExprCompare, FStringPartRef, InterpolatedStringElement, Number, Operator,
    Parameters, Pattern, Singleton, Stmt, StmtFunctionDef, StmtMatch, StmtTry, UnaryOp, WithItem,
};
use ruff_python_parser::{ParseError, parse_expression, parse_expression_range};
use ruff_python_polyfill as polyfill;
use ruff_python_polyfill::call::GETTER;
use ruff_python_polyfill::{Bind, Root};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::config::{Config, Decorator};
use crate::names::Scope;
use crate::source::{AtImport, Definer, MethodId, PlainMember, SETTER, Slice, mangled};

/// Why a function was not lowered, or a call not resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    /// Syntax outside the subset.
    Syntax,
    /// A name that is no local, no function of the slice and no primitive.
    UnknownName,
    /// A method of no slice model, no primitive and not in the boundary. The
    /// call is lowered and asks the host, which refuses it by default.
    UnknownMethod,
    /// A generator expression not declared in `[generators]`.
    Generator,
    /// `super()` with no further definition in the slice.
    Super,
    Decorator,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Syntax => "syntax_not_in_subset",
            Self::UnknownName => "name_not_resolved",
            Self::UnknownMethod => "method_not_resolved",
            Self::Generator => "generator_not_declared_eager",
            Self::Super => "super_leaves_the_slice",
            Self::Decorator => "decorator_not_known",
        }
    }

    /// What would melt it.
    pub fn remedy(self) -> &'static str {
        match self {
            Self::Syntax => "extend ruff_python_lower",
            Self::UnknownName => "add a slice module, an alias or a polyfill primitive",
            Self::UnknownMethod => "add a slice module or a boundary call",
            Self::Generator => "declare it in [generators] with the reason",
            Self::Super => "add the module that defines the parent",
            Self::Decorator => "extend ruff_python_lower",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Residual {
    pub reason: Reason,
    pub what: String,
    pub at: String,
}

/// How sure an edge of the call graph is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Edge {
    /// The callee is named by the source: a function, a `super()`, or a method
    /// on a receiver whose model the source states.
    Resolved,
    /// The receiver's model is only known when it runs: the callee is the
    /// method of any model that has it.
    MayDispatch,
    /// Answered by the host.
    Host,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Call {
    pub edge: Edge,
    pub callee: String,
    pub range: (u32, u32),
}

/// What is compiled: a method definition, a module function or a constant.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unit {
    Method {
        model: String,
        name: String,
        /// 0 is the first definition; the last one overrides.
        nth: usize,
    },
    Function {
        module: usize,
        name: String,
    },
    Constant {
        module: usize,
        name: String,
    },
    /// What a module does when it is imported: its functions that others of the
    /// slice decorate, and what it calls of the slice.
    Import {
        module: usize,
    },
    /// Of a class that is no model.
    Member {
        class: String,
        name: String,
    },
}

#[derive(Debug, Clone)]
pub struct Lowered {
    pub unit: Unit,
    /// `account.tax._flatten` or `odoo.tools.float_utils.float_round`.
    pub qualified: String,
    pub ident: String,
    pub module: usize,
    pub range: (u32, u32),
    pub lines: (usize, usize),
    /// The generated function, a stub when `failed` is set.
    pub code: String,
    pub failed: Option<Residual>,
    pub calls: BTreeSet<Call>,
}

#[derive(Debug, Default)]
pub struct Program {
    pub units: Vec<Lowered>,
    /// Calls that were lowered and cannot succeed without the host.
    pub open: BTreeSet<Residual>,
    pub primitives: BTreeSet<String>,
    pub eager: BTreeSet<String>,
    /// The names by which attributes are read and methods called: the codebook.
    pub names: BTreeSet<String>,
    /// `(method, what a call on a receiver of any model names)`.
    pub implements: BTreeSet<(String, String)>,
    /// The classes that the program reaches.
    pub classes: BTreeSet<String>,
    /// The texts for people that a call of `_()` writes out, by module.
    pub terms: BTreeSet<(String, String)>,
    /// The units that only `slice.named` reaches.
    pub named: BTreeSet<Unit>,
    /// Those of them that a method of `slice.apart` reaches.
    pub behind: BTreeSet<Unit>,
}

type R<T = String> = Result<T, Residual>;

/// What a comprehension does with the code of its elements.
type Emit = Box<dyn Fn(&[String]) -> String>;

/// Builtins that read an iterable to its end, so that a generator expression
/// may be collected first.
const CONSUMERS: &[&str] = &[
    "collections.Counter",
    "sum",
    "min",
    "max",
    "sorted",
    "list",
    "set",
    "tuple",
    "dict",
    "frozenset",
    "odoo.frozendict",
];

/// Methods that do.
const CONSUMER_METHODS: &[&str] = &["browse", "join"];

/// Methods that take one item before they ask a generator for the next.
const FEEDING_METHODS: &[&str] = &["extend", "update"];

/// The builtin exceptions and the class each derives from.
const EXCEPTIONS: &[(&str, &str)] = &[
    ("Exception", "BaseException"),
    ("ArithmeticError", "Exception"),
    ("AssertionError", "Exception"),
    ("AttributeError", "Exception"),
    ("DeprecationWarning", "Warning"),
    ("IndexError", "LookupError"),
    ("KeyError", "LookupError"),
    ("LookupError", "Exception"),
    ("MemoryError", "Exception"),
    ("NameError", "Exception"),
    ("NotImplementedError", "RuntimeError"),
    ("OSError", "Exception"),
    ("OverflowError", "ArithmeticError"),
    ("PermissionError", "OSError"),
    ("RecursionError", "RuntimeError"),
    ("RuntimeError", "Exception"),
    ("StopIteration", "Exception"),
    ("SyntaxError", "Exception"),
    ("TypeError", "Exception"),
    ("UnboundLocalError", "NameError"),
    ("UnicodeEncodeError", "UnicodeError"),
    ("UnicodeError", "ValueError"),
    ("UserWarning", "Warning"),
    ("ValueError", "Exception"),
    ("Warning", "Exception"),
    ("ZeroDivisionError", "ArithmeticError"),
];

/// Decorators that do not change what a call does here: they state triggers or
/// that `self` carries no records.
const TRANSPARENT: &[&str] = &[
    "odoo.api.model",
    "odoo.api.depends",
    "odoo.api.depends_context",
    "odoo.api.constrains",
    "odoo.api.onchange",
    "odoo.api.ondelete",
    "odoo.api.readonly",
    "odoo.api.private",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Plain,
    Cell,
}

#[derive(Debug)]
struct Frame {
    locals: BTreeMap<String, Mode>,
    /// A function body, as opposed to a comprehension within one.
    function: bool,
    /// What the function imports itself: local to qualified name.
    imports: BTreeMap<String, String>,
}

impl Frame {
    /// Of what is no function of the source.
    fn plain() -> Self {
        Self {
            locals: BTreeMap::new(),
            function: true,
            imports: BTreeMap::new(),
        }
    }
}

/// What `break`, `continue` and `return` have to leave, innermost last.
enum Block {
    Loop {
        /// The flag a `break` sets, when the loop has an `else`.
        broke: Option<String>,
    },
    /// The statements of a `try`: a closure of their own, which reports how it
    /// was left.
    Try,
}

/// The parts of a function with `contextlib.contextmanager`. All its locals are
/// shared cells, so that the second part goes on with those of the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// Of any other function.
    Whole,
    /// Up to where it yields.
    Entry,
    /// From there on.
    Exit,
}

pub struct Lowerer<'a> {
    slice: &'a Slice,
    config: &'a Config,
    out: Program,
    queue: VecDeque<Unit>,
    /// What the roots call of `slice.apart`, until they are done.
    apart: Option<Vec<Unit>>,
    seen: BTreeSet<Unit>,
    /// What the program reads or calls by name: a class that it reaches is
    /// compiled as far as that.
    names: BTreeSet<String>,
    /// What each module does with functions of the slice when it is imported.
    imports: BTreeMap<usize, Imported>,
}

/// What a module does with functions of the slice when it is imported.
#[derive(Debug, Clone, Default)]
struct Imported {
    /// The names of the functions that it decorates with them.
    functions: BTreeSet<String>,
    /// Where the expressions are that call them for what they do.
    expressions: BTreeSet<TextSize>,
}

impl Imported {
    fn is_empty(&self) -> bool {
        self.functions.is_empty() && self.expressions.is_empty()
    }
}

/// What evaluating an expression calls and which names it binds, wherever in it.
/// The body of a lambda is not evaluated then.
#[derive(Default)]
struct Evaluated<'a> {
    calls: Vec<&'a Expr>,
    binds: Vec<&'a Expr>,
}

impl<'a> Evaluated<'a> {
    fn by(expr: &'a Expr) -> Self {
        let mut out = Self::default();
        out.visit_expr(expr);
        out
    }
}

impl<'a> Visitor<'a> for Evaluated<'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    self.visit_parameters(parameters);
                }
                return;
            }
            Expr::Call(call) => self.calls.push(&call.func),
            Expr::Named(_) => self.binds.push(expr),
            _ => {}
        }
        visitor::walk_expr(self, expr);
    }
}

/// A special method, which nobody has to name.
fn is_special(name: &str) -> bool {
    name.starts_with("__") && name.trim_end_matches(SETTER).ends_with("__")
}

/// How a generated function that takes arguments opens.
const OPENS: &str = "(ctx: &rt::Ctx, args: rt::Args) -> rt::R {\n";

fn ident(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

impl<'a> Lowerer<'a> {
    pub fn new(slice: &'a Slice, config: &'a Config) -> Self {
        Self {
            slice,
            config,
            out: Program::default(),
            queue: VecDeque::new(),
            apart: Some(Vec::new()),
            seen: BTreeSet::new(),
            names: BTreeSet::new(),
            imports: BTreeMap::new(),
        }
    }

    /// What importing a module does with functions of the slice, which may keep
    /// something somewhere or change what a constant holds.
    fn imported(&mut self, module: usize) -> &Imported {
        if !self.imports.contains_key(&module) {
            let source = &self.slice.modules[module];
            let mut is_ours = |callee: &Expr| {
                let name = source.qualified(callee);
                let target = name.and_then(|name| self.resolve(&name));
                matches!(target, Some(Target::Unit(Unit::Function { .. })))
            };
            let mut out = Imported::default();
            for stmt in source.at_import() {
                match stmt {
                    AtImport::Decorates(function) => {
                        let ours = function.decorator_list.iter().any(|d| {
                            is_ours(
                                d.expression
                                    .as_call_expr()
                                    .map_or(&d.expression, |c| &c.func),
                            )
                        });
                        if ours {
                            out.functions.insert(function.name.to_string());
                        }
                    }
                    AtImport::Evaluates(e) => {
                        if Evaluated::by(e).calls.into_iter().any(&mut is_ours) {
                            out.expressions.insert(e.range().start());
                        }
                    }
                }
            }
            self.imports.insert(module, out);
        }
        &self.imports[&module]
    }

    /// Reach a class: its special methods, and what the program names of it and
    /// of those it derives from.
    fn class(&mut self, name: &str) {
        let slice = self.slice;
        for of in slice.plain_lineage(name).0 {
            if !self.out.classes.insert(of.clone()) {
                continue;
            }
            let Some(class) = slice.classes.get(&of) else {
                continue;
            };
            let members = class.members.keys().filter(|member| {
                let called = member.trim_end_matches(SETTER);
                is_special(member)
                    || self.names.contains(called)
                    || class.items.iter().any(|(item, _)| item == called)
            });
            let members: Vec<String> = members.cloned().collect();
            for member in members {
                self.member(&of, member);
            }
        }
    }

    fn member(&mut self, class: &str, name: String) {
        let called = name.trim_end_matches(SETTER);
        let any = format!("{}::any::{called}", self.config.namespace);
        let unit = Unit::Member {
            class: class.to_owned(),
            name,
        };
        self.out.implements.insert((self.symbol(&unit), any));
        self.enqueue(unit);
    }

    /// Something reads or calls `name`. Whether any class has it.
    fn name(&mut self, name: &str) -> bool {
        let slice = self.slice;
        let setter = format!("{name}{SETTER}");
        let own = [name, &setter];
        let classes = slice.classes.iter();
        let has: Vec<(&String, &str)> = classes
            .flat_map(|(class, of)| own.map(|name| (class, name, of.members.contains_key(name))))
            .filter_map(|(class, name, has)| has.then_some((class, name)))
            .collect();
        if self.names.insert(name.to_owned()) {
            for (class, name) in &has {
                if self.out.classes.contains(*class) {
                    self.member(class, (*name).to_owned());
                }
            }
        }
        !has.is_empty()
    }

    /// Whether a qualified name is what a module of the slice has once.
    fn is_a_constant(&self, name: &str) -> bool {
        let known = |name: &str| {
            polyfill::builtins::NAMES.contains(&name)
                || self.slice.classes.contains_key(name)
                || self.config.boundary.functions.iter().any(|f| f == name)
        };
        for name in self.config.names(name) {
            if self.config.aliases.contains_key(&name) {
                continue;
            }
            if known(&name) {
                return false;
            }
            if let Some((owner, last)) = name.rsplit_once('.')
                && let Some(module) = self.slice.module(owner)
            {
                return self.slice.modules[module].constant(last).is_some();
            }
        }
        false
    }

    /// The class that a qualified name means.
    fn class_named(&self, name: &str) -> Option<String> {
        self.config
            .names(name)
            .find(|name| self.slice.classes.contains_key(name))
    }

    /// Compile the roots and everything they reach.
    pub fn run(mut self) -> anyhow::Result<Program> {
        let config = self.config;
        for apart in &config.slice.apart {
            let (model, name) = apart.rsplit_once('.').unwrap_or_default();
            if self.definitions(model, name).is_empty() {
                anyhow::bail!("[slice] sets {apart} apart, which is no method of it");
            }
        }
        self.reach(&config.slice.roots)?;
        let run = self.seen.clone();
        for unit in self.apart.take().unwrap_or_default() {
            self.enqueue(unit);
        }
        self.reach(&config.slice.apart)?;
        self.out.behind = self.seen.difference(&run).cloned().collect();
        // A body under the name of what the host answers would be found before
        // the host is asked, by the callers that the boundary cut off.
        // Only a method of a model is: `calls` says nothing of a function or of a
        // class that is no model.
        let cut = config.slice.named.iter().find(|root| {
            root.rsplit_once('.').is_some_and(|(model, name)| {
                !self.definitions(model, name).is_empty() && config.boundary.cuts(model, name)
            })
        });
        if let Some(root) = cut {
            anyhow::bail!("[slice] names {root}, which [boundary] has the host answer");
        }
        self.reach(&config.slice.named)?;
        self.out.named = self.seen.difference(&run).cloned().collect();
        self.out.units.sort_by(|a, b| a.unit.cmp(&b.unit));
        let mut names = BTreeMap::new();
        for unit in &self.out.units {
            if let Some(other) = names.insert(&unit.ident, &unit.qualified) {
                anyhow::bail!(
                    "{other} and {} would both be the Rust function {}",
                    unit.qualified,
                    unit.ident
                );
            }
        }
        Ok(self.out)
    }

    /// Compile `roots` and everything they reach that is not compiled yet.
    fn reach(&mut self, roots: &[String]) -> anyhow::Result<()> {
        for root in roots {
            // A class, or a member of one that only the host names.
            if self.slice.classes.contains_key(root) {
                self.class(root);
                continue;
            }
            if let Some((class, name)) = root.rsplit_once('.')
                && self.slice.classes.contains_key(class)
            {
                if !self.name(name) {
                    anyhow::bail!("root {root} is no member of the class");
                }
                self.class(class);
                continue;
            }
            let Some((owner, name)) = root.rsplit_once('.') else {
                anyhow::bail!("root {root} is not model.method or module.function");
            };
            if self
                .slice
                .methods
                .contains_key(&(owner.to_owned(), name.to_owned()))
            {
                self.method(owner, name);
            } else if let Some(module) = self.slice.module(owner)
                && self.slice.modules[module].function(name).is_some()
            {
                self.enqueue(Unit::Function {
                    module,
                    name: name.to_owned(),
                });
            } else {
                anyhow::bail!("root {root} is in no module of the slice");
            }
        }
        while let Some(unit) = self.queue.pop_front() {
            self.unit(unit);
        }
        Ok(())
    }

    fn enqueue(&mut self, unit: Unit) {
        if let (Some(later), Unit::Method { model, name, .. }) = (&mut self.apart, &unit)
            && self.config.slice.apart.iter().any(|apart| {
                let apart = apart.rsplit_once('.');
                apart.is_some_and(|(of, method)| of == model && method == name)
            })
        {
            later.push(unit);
            return;
        }
        if self.seen.insert(unit.clone()) {
            self.queue.push_back(unit);
        }
    }

    fn definitions(&self, model: &str, name: &str) -> &'a [MethodId] {
        self.slice
            .methods
            .get(&(model.to_owned(), name.to_owned()))
            .map_or(&[], Vec::as_slice)
    }

    /// Reach the overriding definition of a method. Returns its symbol.
    fn method(&mut self, model: &str, name: &str) -> String {
        let nth = self.definitions(model, name).len() - 1;
        self.enqueue(Unit::Method {
            model: model.to_owned(),
            name: name.to_owned(),
            nth,
        });
        self.symbol(&Unit::Method {
            model: model.to_owned(),
            name: name.to_owned(),
            nth,
        })
    }

    fn symbol(&self, unit: &Unit) -> String {
        symbol(self.slice, &self.config.namespace, unit)
    }

    fn rust_ident(&self, unit: &Unit) -> String {
        match unit {
            Unit::Method { model, name, nth } => {
                let base = format!("{}__{}", ident(model), ident(name));
                if *nth + 1 == self.definitions(model, name).len() {
                    base
                } else {
                    format!("{base}__{nth}")
                }
            }
            Unit::Function { module, name } => {
                format!(
                    "{}__{}",
                    ident(&self.slice.modules[*module].name),
                    ident(name)
                )
            }
            Unit::Constant { module, name } => {
                format!(
                    "{}__const_{}",
                    ident(&self.slice.modules[*module].name),
                    ident(name)
                )
            }
            Unit::Member { class, name } => format!("{}__{}", ident(class), ident(name)),
            Unit::Import { module } => {
                format!("{}__import", ident(&self.slice.modules[*module].name))
            }
        }
    }

    /// For a method that a part of the application puts on top of another
    /// part's: where the host does not have the part, the method below it runs
    /// in its place, as if the part had never defined one. The answer is the
    /// code that begins the method, and the method below.
    ///
    /// Below the first definition of a model is what the model inherits. A
    /// method that nothing below defines is a method of the part alone, which
    /// nobody calls where the part is not; it has no check. Neither has a
    /// method of a model that the part makes.
    ///
    /// A name that is a method in one place and a class attribute in another
    /// has two lists of definitions, and which of the two is below is not
    /// decided here: that is an error, which says the name. So is a method
    /// with more than one below it, for the models that inherit it.
    fn where_installed(
        &mut self,
        model: &str,
        method: &str,
        nth: usize,
    ) -> Result<Option<(String, Unit)>, String> {
        let slice = self.slice;
        let definitions = self.definitions(model, method);
        let parts = &self.config.slice;
        let part = |id: &MethodId| parts.part(&slice.modules[id.module].name);
        let Some(here) = part(&definitions[nth]) else {
            return Ok(None);
        };
        // A model that the part itself makes has no records where the part is
        // not.
        let makes = slice.made_in.get(model);
        if makes.is_some_and(|module| parts.part(&slice.modules[*module].name) == Some(here)) {
            return Ok(None);
        }
        let other = match method.strip_suffix(GETTER) {
            Some(plain) => plain.to_owned(),
            None => format!("{method}{GETTER}"),
        };
        let mixed = slice.heirs(model).iter().any(|heir| {
            let lineage = slice.lineage(heir).unwrap_or_default();
            lineage
                .iter()
                .any(|m| slice.methods.contains_key(&(m.clone(), other.clone())))
        });
        if mixed {
            let plain = method.trim_end_matches(GETTER);
            return Err(format!(
                "{model}.{plain} of {here}, a method and a class attribute"
            ));
        }
        self.below_installed(model, method, nth, here)
    }

    /// The nearest definition below `nth` that is not of the part `here`: what
    /// the part itself has below is gone with it.
    fn below_installed(
        &mut self,
        model: &str,
        method: &str,
        nth: usize,
        here: &str,
    ) -> Result<Option<(String, Unit)>, String> {
        let slice = self.slice;
        let parts = &self.config.slice;
        let part = |id: &MethodId| parts.part(&slice.modules[id.module].name);
        let plain = method.trim_end_matches(GETTER);
        let (mut below, mut nth) = (model.to_owned(), nth);
        loop {
            (below, nth) = match nth.checked_sub(1) {
                Some(nth) => (below, nth),
                None => {
                    // Below the first definition of a model is what it inherits,
                    // which must be the same for whatever inherits from it.
                    let heirs = slice.heirs(&below);
                    let mut next = heirs
                        .iter()
                        .map(|heir| slice.definer(heir, method, Some(&below)));
                    let Some(first) = next.next() else {
                        return Ok(None);
                    };
                    if next.any(|other| other != first) {
                        return Err(format!(
                            "{model}.{plain} of {here}, with more than one method below {below}"
                        ));
                    }
                    let next = match first {
                        Definer::Model(next) => next,
                        Definer::Nobody => return Ok(None),
                        Definer::Unknown => {
                            return Err(format!(
                                "{model}.{plain} of {here}, with what is below {below} not known"
                            ));
                        }
                    };
                    if self.config.boundary.cuts_only(&next, plain) {
                        return Err(format!(
                            "{model}.{plain} of {here}, with the host's {next}.{plain} below"
                        ));
                    }
                    let Some(last) = self.definitions(&next, method).len().checked_sub(1) else {
                        return Ok(None);
                    };
                    (next, last)
                }
            };
            if part(&self.definitions(&below, method)[nth]) != Some(here) {
                break;
            }
        }
        let unit = Unit::Method {
            model: below,
            name: method.to_owned(),
            nth,
        };
        let ident = self.rust_ident(&unit);
        let code = format!(
            "    if !rt::call::installed(ctx, {here:?})? {{\n        return self::{ident}(ctx, args);\n    }}\n"
        );
        Ok(Some((code, unit)))
    }

    fn unit(&mut self, unit: Unit) {
        let name = self.rust_ident(&unit);
        // What a method begins with where its part may not be installed, also
        // when the rest of it is not lowered.
        let mut installed = String::new();
        let (module, qualified, range, result) = match &unit {
            Unit::Method {
                model,
                name: method,
                nth,
            } => {
                let id = self.definitions(model, method)[*nth];
                let slice = self.slice;
                let qualified = format!("{model}.{}", method.trim_end_matches(GETTER));
                let below = self.where_installed(model, method, *nth);
                let mixed = below.as_ref().err().cloned();
                let below = below.ok().flatten().map(|(code, below)| {
                    installed = code;
                    let symbol = self.symbol(&below);
                    self.enqueue(below);
                    symbol
                });
                let mut body = Body::new(self, id.module, &qualified);
                body.owner = Some((model.clone(), method.clone(), *nth));
                if let Some(symbol) = below {
                    body.call_edge(Edge::Resolved, symbol, slice.range(id));
                }
                let (range, code) = match slice.def(id) {
                    Some(def) => (def.range(), body.def(def, &name)),
                    None => {
                        let range = slice.range(id);
                        (range, body.class_attribute(id, range, &name))
                    }
                };
                // The check comes first in whatever the method is: a function or
                // the value of a class attribute.
                let code = code.map(|code| code.replacen(OPENS, &format!("{OPENS}{installed}"), 1));
                let code = match mixed {
                    Some(what) => Err(Residual {
                        reason: Reason::Syntax,
                        what,
                        at: slice.modules[id.module].loc(&range),
                    }),
                    None => code,
                };
                let calls = body.calls;
                (id.module, qualified, range, (code, calls))
            }
            Unit::Function {
                module,
                name: function,
            } => {
                let Some(def) = self.slice.modules[*module].function(function) else {
                    return;
                };
                let qualified = format!("{}.{function}", self.slice.modules[*module].name);
                let mut body = Body::new(self, *module, &qualified);
                let code = body.def(def, &name);
                let calls = body.calls;
                (*module, qualified, def.range(), (code, calls))
            }
            Unit::Import { module } => {
                let source = &self.slice.modules[*module];
                let qualified = format!("{}.<module>", source.name);
                let mut body = Body::new(self, *module, &qualified);
                let code = body.import_module(&name);
                let calls = body.calls;
                (*module, qualified, TextRange::default(), (code, calls))
            }
            Unit::Member {
                class,
                name: member,
            } => {
                let slice = self.slice;
                let Some(of) = slice.classes.get(class) else {
                    return;
                };
                let Some(PlainMember { id, bind }) = of.members.get(member) else {
                    return;
                };
                let qualified = format!("{class}.{}", member.trim_end_matches(SETTER));
                let mut body = Body::new(self, id.module, &qualified);
                body.within = Some(class.clone());
                let (range, code) = match slice.def(*id) {
                    Some(def) => {
                        body.bound = *bind != Bind::Static || member == "__new__";
                        (def.range(), body.def(def, &name))
                    }
                    None => {
                        let range = slice.range(*id);
                        let root = slice.plain_lineage(class).1;
                        let is_enum = matches!(root, Root::Enum | Root::IntEnum);
                        let mut items = of.items.iter().filter(|_| is_enum);
                        let item = items.find(|(item, _)| item == member);
                        let code = match item {
                            Some((item, number)) => body.enum_item(range, &name, item, *number),
                            None => body.class_attribute(*id, range, &name),
                        };
                        (range, code)
                    }
                };
                let calls = body.calls;
                (id.module, qualified, range, (code, calls))
            }
            Unit::Constant {
                module,
                name: constant,
            } => {
                let Some(value) = self.slice.modules[*module].constant(constant) else {
                    return;
                };
                let qualified = format!("{}.{constant}", self.slice.modules[*module].name);
                let mut body = Body::new(self, *module, &qualified);
                body.frames.push(Frame::plain());
                let code = body.expr(value).map(|v| {
                    format!(
                        "pub fn {name}(ctx: &rt::Ctx) -> rt::R {{\n    ctx.global({qualified:?}, |ctx| Ok({v}))\n}}\n"
                    )
                });
                let calls = body.calls;
                (*module, qualified, value.range(), (code, calls))
            }
        };
        let source = &self.slice.modules[module];
        let lines = (source.line(range.start()), source.line(range.end()));
        let place = format!("{}:{}-{}", source.path, lines.0, lines.1);
        let (code, failed) = match result.0 {
            Ok(code) => (format!("/// `{qualified}`, {place}\n{code}"), None),
            Err(why) => {
                let what = format!(
                    "{qualified}: {} ({}) at {}",
                    why.reason.as_str(),
                    why.what,
                    why.at
                );
                let parameters = if matches!(unit, Unit::Constant { .. } | Unit::Import { .. }) {
                    "_ctx: &rt::Ctx"
                } else if installed.is_empty() {
                    "_ctx: &rt::Ctx, _args: rt::Args"
                } else {
                    "ctx: &rt::Ctx, args: rt::Args"
                };
                (
                    format!(
                        "/// `{qualified}`, {place}. Not lowered.\npub fn {name}({parameters}) -> rt::R {{\n{installed}    rt::call::not_lowered({what:?})\n}}\n"
                    ),
                    Some(why),
                )
            }
        };
        let lowered = Lowered {
            qualified,
            ident: name,
            module,
            range: (range.start().to_u32(), range.end().to_u32()),
            lines,
            code,
            failed,
            calls: result.1,
            unit,
        };
        self.out.units.push(lowered);
    }

    /// Follow aliases and re-exports of a qualified name.
    fn resolve(&mut self, qualified: &str) -> Option<Target> {
        for name in self.config.names(qualified) {
            // What the configuration gives another meaning has that one, also
            // where the slice defines the name.
            if self.config.aliases.contains_key(&name) {
                continue;
            }
            if self.slice.classes.contains_key(&name) {
                return Some(Target::Class(name));
            }
            if let Some(primitive) = polyfill::builtins::NAMES.iter().find(|n| **n == name) {
                self.out.primitives.insert((*primitive).to_owned());
                return Some(Target::Primitive(primitive));
            }
            if let Some(constant) = polyfill::builtins::CONSTANTS.iter().find(|n| **n == name) {
                self.out.primitives.insert((*constant).to_owned());
                return Some(Target::Constant(constant));
            }
            if self.config.boundary.functions.contains(&name) {
                return Some(Target::Host(name));
            }
            if let Some((owner, last)) = name.rsplit_once('.')
                && let Some(module) = self.slice.module(owner)
            {
                let source = &self.slice.modules[module];
                if source.function(last).is_some() {
                    return Some(Target::Unit(Unit::Function {
                        module,
                        name: last.to_owned(),
                    }));
                }
                if source.constant(last).is_some() {
                    return Some(Target::Unit(Unit::Constant {
                        module,
                        name: last.to_owned(),
                    }));
                }
            }
            if let Some((class, last)) = name.rsplit_once('.')
                && let Some((owner, class)) = class.rsplit_once('.')
                && let Some(module) = self.slice.module(owner)
                && let Some((model, nth)) = self.slice.static_method(module, class, last)
                // The host is asked with records, of which there are none.
                && !self.config.boundary.cuts(model, last)
            {
                return Some(Target::Static(Unit::Method {
                    model: model.to_owned(),
                    name: last.to_owned(),
                    nth,
                }));
            }
        }
        None
    }
}

impl Lowerer<'_> {
    /// The class an exception class derives from; `None` for an unknown one.
    fn parent<'s>(&'s self, kind: &str) -> Option<&'s str> {
        EXCEPTIONS
            .iter()
            .find(|(name, _)| *name == kind)
            .map(|(_, parent)| *parent)
            .or_else(|| self.config.exceptions.get(kind).map(String::as_str))
    }
}

enum Target {
    Primitive(&'static str),
    /// A primitive that is a value.
    Constant(&'static str),
    Unit(Unit),
    /// A static method of a model, which its class names.
    Static(Unit),
    /// A class that is no model.
    Class(String),
    /// A function that the host answers.
    Host(String),
}

/// One function being lowered.
struct Body<'l, 'a> {
    l: &'l mut Lowerer<'a>,
    module: usize,
    /// The dotted path of the function, extended by nested functions.
    path: Vec<String>,
    /// The method this is: model, name and which definition.
    owner: Option<(String, String, usize)>,
    /// The class that is no model, of a member of one.
    within: Option<String>,
    /// Whether that member takes the object or the class first.
    bound: bool,
    /// Whether the function is a context manager.
    context_manager: bool,
    /// By what the results of the function are kept, if they are: expressions
    /// over its arguments.
    kept: Option<Vec<Expr>>,
    /// The defaults of a nested function that are evaluated where it is defined,
    /// by where they stand, and the variable that has each.
    defaults: BTreeMap<u32, String>,
    /// Which part of a context manager is lowered.
    part: Part,
    /// The name of the receiver parameter, while nothing rebinds it.
    receiver: Option<String>,
    /// The name of that parameter, whatever is bound to it: `super()` takes it.
    first: Option<String>,
    frames: Vec<Frame>,
    blocks: Vec<Block>,
    /// The variables of the exceptions being handled, for a bare `raise`.
    handling: Vec<String>,
    /// Set while a generator function is lowered.
    generator: Vec<Option<Yields>>,
    calls: BTreeSet<Call>,
    fresh: usize,
}

fn string(s: &str) -> String {
    format!("{s:?}")
}

fn float(f: f64) -> String {
    format!("rt::Value::Float({f:?}f64)")
}

const TRUE: &str = "rt::Value::Bool(true)";
const FALSE: &str = "rt::Value::Bool(false)";
const NONE: &str = "rt::Value::None";

/// Whether nothing in an expression can show when it was made, as
/// [`Lowerer::display`] takes it.
fn is_display(e: &Expr) -> bool {
    match e {
        Expr::List(l) => l.elts.iter().all(is_display),
        Expr::Tuple(t) => t.elts.iter().all(is_display),
        Expr::Dict(d) => d.is_empty(),
        Expr::UnaryOp(u) => u.op == UnaryOp::USub && matches!(&*u.operand, Expr::NumberLiteral(_)),
        e => e.is_literal_expr(),
    }
}

/// Whether a list is written in an expression, at any depth of its tuples.
fn has_a_list(e: &Expr) -> bool {
    match e {
        Expr::List(_) => true,
        Expr::Tuple(t) => t.elts.iter().any(has_a_list),
        _ => false,
    }
}

impl<'l, 'a> Body<'l, 'a> {
    fn new(l: &'l mut Lowerer<'a>, module: usize, path: &str) -> Self {
        Self {
            l,
            module,
            path: vec![path.to_owned()],
            owner: None,
            within: None,
            bound: false,
            context_manager: false,
            defaults: BTreeMap::new(),
            kept: None,
            part: Part::Whole,
            receiver: None,
            first: None,
            frames: Vec::new(),
            blocks: Vec::new(),
            handling: Vec::new(),
            generator: Vec::new(),
            calls: BTreeSet::new(),
            fresh: 0,
        }
    }

    /// A name by its place in the codebook.
    fn place(&mut self, name: &str) -> String {
        self.l.out.names.insert(name.to_owned());
        format!("n::_{name}")
    }

    fn temp(&mut self, prefix: &str) -> String {
        self.fresh += 1;
        format!("{prefix}{}", self.fresh)
    }

    fn fail<T>(&self, node: &impl Ranged, reason: Reason, what: impl Into<String>) -> R<T> {
        Err(Residual {
            reason,
            what: what.into(),
            at: self.l.slice.modules[self.module].loc(node),
        })
    }

    fn syntax<T>(&self, node: &impl Ranged, what: &str) -> R<T> {
        self.fail(node, Reason::Syntax, what)
    }

    /// An error of the system is given a message here. From a number and a text
    /// Python makes one of another class, with a message of both.
    fn message_of(&mut self, kind: &str, c: &ExprCall) -> R<()> {
        let given = &c.arguments.args;
        if matches!(kind, "OSError" | "PermissionError")
            && (given.len() > 1 || given.iter().any(Expr::is_starred_expr))
        {
            return self.syntax(c, "an error of the system with its number");
        }
        Ok(())
    }

    /// A call of a function that the host answers.
    fn host_edge(&mut self, function: &str, range: TextRange) {
        let name = self.l.config.boundary.asked(function);
        let callee = format!("{}::host::{name}", self.l.config.namespace);
        self.call_edge(Edge::Host, callee, range);
    }

    fn call_edge(&mut self, edge: Edge, callee: String, range: TextRange) {
        self.calls.insert(Call {
            edge,
            callee,
            range: (range.start().to_u32(), range.end().to_u32()),
        });
    }

    // ── functions ─────────────────────────────────────────────────────────

    /// What a function imports is known by name in it and what is in it.
    fn imported_names(&self, scope: &Scope) -> BTreeMap<String, String> {
        let module = &self.l.slice.modules[self.module];
        let names = scope.imports.iter().map(|(local, (level, from, name))| {
            let base = module.import_base(*level, from.as_deref());
            (local.clone(), format!("{base}.{name}"))
        });
        names.collect()
    }

    /// A class attribute as a method that reads it. Its value is made once.
    fn class_attribute(&mut self, id: MethodId, range: TextRange, name: &str) -> R {
        let slice = self.l.slice;
        let Some((value, taken)) = slice.class_value(id) else {
            return self.syntax(&range, "this class attribute");
        };
        // `property(attrgetter("x"))` reads `x` of the object it is asked for.
        if self.within.is_some()
            && let Some(read) =
                crate::source::getter_of(value, &slice.modules[id.module], slice.class_before(id))
        {
            // What it reads is reached with it, where a class defines that.
            self.l.name(read);
            let read = self.place(read);
            return Ok(format!(
                "pub fn {name}(ctx: &rt::Ctx, args: rt::Args) -> rt::R {{\nmatch args.pos.first() {{\nSome(this) => rt::ops::attr(ctx, this, {read}),\nNone => Err(rt::Exc::type_error(\"a property is read of an object\")),\n}}\n}}\n"
            ));
        }
        self.frames.push(Frame::plain());
        let mut code = String::new();
        for (name, model, nth) in taken {
            // The very value that this name has, not another one like it.
            let unit = match &self.within {
                Some(class) => Unit::Member {
                    name: mangled(class, name),
                    class: model,
                },
                None => Unit::Method {
                    model,
                    name: format!("{name}{GETTER}"),
                    nth,
                },
            };
            let _ = writeln!(
                code,
                "let l_{name} = self::{}(ctx, rt::Args::new())?;",
                self.l.rust_ident(&unit)
            );
            let symbol = self.l.symbol(&unit);
            self.call_edge(Edge::Resolved, symbol, range);
            self.l.enqueue(unit);
            if let Some(frame) = self.frames.last_mut() {
                frame.locals.insert(name.to_owned(), Mode::Plain);
            }
        }
        let value = self.expr(value)?;
        self.frames.pop();
        let key = format!("{}#{}.{}", self.path[0], id.module, range.start().to_u32());
        let value = format!("ctx.global({key:?}, |ctx| {{\n{code}Ok({value})\n}})");
        // The table of a class says how its functions are bound.
        let (args, value) = match self.within {
            Some(_) => ("_", value),
            None => ("args", format!("rt::ops::class_value({value}?, args)")),
        };
        Ok(format!(
            "pub fn {name}(ctx: &rt::Ctx, {args}: rt::Args) -> rt::R {{\n{value}\n}}\n"
        ))
    }

    /// A member of an enumeration, of which there is one.
    fn enum_item(&mut self, range: TextRange, name: &str, item: &str, number: Option<i64>) -> R {
        let (Some(class), Some(number)) = (self.within.clone(), number) else {
            return self.syntax(&range, "a member of an enumeration that is no integer");
        };
        let key = format!("{class}.{item}");
        Ok(format!(
            "pub fn {name}(ctx: &rt::Ctx, _: rt::Args) -> rt::R {{\nctx.global({key:?}, |ctx| rt::class::enum_item(ctx, {class:?}, {item:?}, rt::Value::Int({number})))\n}}\n"
        ))
    }

    /// Refuse an expression of a module that binds a name of it, which would be a
    /// local here.
    fn binds_nothing(&self, e: &Expr) -> R<()> {
        match Evaluated::by(e).binds.first() {
            Some(named) => self.syntax(named, "a name bound within an expression of a module"),
            None => Ok(()),
        }
    }

    /// What a module does with its functions when it is imported.
    fn import_module(&mut self, name: &str) -> R {
        let source = &self.l.slice.modules[self.module];
        let wanted = self.l.imported(self.module).clone();
        self.frames.push(Frame::plain());
        let mut code = String::new();
        for stmt in source.at_import() {
            let function = match stmt {
                AtImport::Decorates(f) if wanted.functions.contains(f.name.as_str()) => f,
                AtImport::Evaluates(e) if wanted.expressions.contains(&e.range().start()) => {
                    self.binds_nothing(e)?;
                    let _ = writeln!(code, "{};", self.expr(e)?);
                    continue;
                }
                _ => continue,
            };
            if source.function(&function.name).is_none() {
                return self.syntax(function, "a decorated function that is bound twice");
            }
            // The decorators are made in order, and called in reverse.
            let mut made = Vec::new();
            for decorator in &function.decorator_list {
                self.binds_nothing(&decorator.expression)?;
                let by = self.temp("by");
                let _ = writeln!(code, "let {by} = {};", self.expr(&decorator.expression)?);
                made.push(by);
            }
            let unit = Unit::Function {
                module: self.module,
                name: function.name.to_string(),
            };
            let (ident, symbol) = (self.l.rust_ident(&unit), self.l.symbol(&unit));
            self.call_edge(Edge::Resolved, symbol, function.range());
            self.l.enqueue(unit);
            let qualified = format!("{}.{}", source.name, function.name);
            let _ = writeln!(code, "let mut f = rt::func({qualified:?}, self::{ident});");
            for by in made.iter().rev() {
                let _ = writeln!(
                    code,
                    "f = rt::call::call(ctx, &{by}, rt::Args::new().pos(f))?;"
                );
            }
            let _ = writeln!(code, "ctx.bind({qualified:?}, f);");
        }
        self.frames.pop();
        let key = &self.path[0];
        Ok(format!(
            "pub fn {name}(ctx: &rt::Ctx) -> rt::R {{\nctx.import({key:?}, |ctx| {{\n{code}Ok(())\n}})?;\nOk(rt::Value::None)\n}}\n"
        ))
    }

    fn def(&mut self, def: &StmtFunctionDef, name: &str) -> R {
        if def.is_async {
            return self.syntax(def, "an async function");
        }
        let (mut args, mut is_static) = ("args", false);
        // How those of a class bind it is in the table of the class, and what
        // others of the slice do with it happens at the import.
        let imported = self.within.is_none()
            && self.owner.is_none()
            && self
                .l
                .imported(self.module)
                .functions
                .contains(def.name.as_str());
        let decorators = match self.within {
            None if !imported => &def.decorator_list,
            _ => &[][..],
        };
        for decorator in decorators {
            let config = self.l.config;
            let named = |of: &Expr| match of {
                Expr::Call(c) => self.dotted(&c.func),
                e => self.dotted(e),
            };
            let of_kind = |known: &Option<String>, kind| {
                let mut names = known.iter().flat_map(|d| config.names(d));
                names.any(|d| config.decorators.get(&d) == Some(&kind))
            };
            // Only what keeps results may stand in one: how a class binds a method says a
            // decorator that is there by itself.
            let applied = match &decorator.expression {
                Expr::Call(call)
                    if of_kind(&named(&decorator.expression), Decorator::Conditional) =>
                {
                    match (&*call.arguments.args, &*call.arguments.keywords) {
                        ([condition, other], [])
                            if !condition.is_starred_expr()
                                && of_kind(&named(other), Decorator::Kept) =>
                        {
                            other
                        }
                        _ => &decorator.expression,
                    }
                }
                other => other,
            };
            let known = named(applied);
            let is = |wanted| {
                known
                    .as_deref()
                    .is_some_and(|d| config.names(d).any(|d| d == wanted))
            };
            if is("odoo.api.model_create_multi") {
                args = "rt::call::create_multi(args)";
                continue;
            }
            if self.owner.is_some() && known.as_deref() == Some("staticmethod") {
                args = "rt::call::of_static(args)";
                is_static = true;
                continue;
            }
            // A model's class and its records find the same methods of the class.
            if self.owner.is_some()
                && known.as_deref() == Some("classmethod")
                && only_calls_methods_of_first(&def.parameters, &def.body, self.l.slice)
            {
                continue;
            }
            if known.as_deref() == Some("contextlib.contextmanager") {
                self.context_manager = true;
                continue;
            }
            let keeps = of_kind(&known, Decorator::Kept);
            // Above another decorator it would keep what that one makes.
            if keeps && self.owner.is_some() && self.kept.is_none() {
                self.kept = Some(self.kept_by(applied)?);
                continue;
            }
            let getter = known.as_deref() == Some("property") && self.owner.is_some();
            let transparent = known.as_deref().is_some_and(|d| {
                config.names(d).any(|d| {
                    TRANSPARENT.contains(&&*d)
                        || config.decorators.get(&d) == Some(&Decorator::Transparent)
                })
            });
            if !getter && !transparent {
                return self.fail(
                    decorator,
                    Reason::Decorator,
                    known.unwrap_or_else(|| "expression".into()),
                );
            }
        }
        let mut scope = Scope::function(&def.parameters, &def.body);
        if self.context_manager {
            scope.captured.extend(scope.bound.iter().cloned());
        }
        if self.owner.is_some() && !is_static || self.bound {
            let first = def.parameters.iter_non_variadic_params().next();
            self.first = first.map(|p| p.name().to_string());
            self.receiver = self
                .first
                .clone()
                .filter(|_| !rebinds_first(&def.parameters, &def.body));
        }
        let body = self.function_body(&def.parameters, &def.body, &scope, def.name.as_str())?;
        let frame = self.path[0].clone();
        Ok(format!(
            "pub fn {name}(ctx: &rt::Ctx, args: rt::Args) -> rt::R {{\n    let run = |ctx: &rt::Ctx, args: rt::Args| -> rt::R {{\n{body}    }};\n    rt::call::pending()?;\n    rt::call::left(run(ctx, {args}), {frame:?})\n}}\n"
        ))
    }

    /// What the texts that a decorator is given say, as expressions.
    fn kept_by(&mut self, decorator: &Expr) -> R<Vec<Expr>> {
        let Expr::Call(call) = decorator else {
            return self.syntax(decorator, "a decorator that keeps results, uncalled");
        };
        let source = &self.l.slice.modules[self.module].text;
        let mut by = Vec::new();
        for argument in &call.arguments.args {
            let text = argument.as_string_literal_expr();
            let parsed = text.map(|text| match text.as_single_part_string() {
                // At its place in the file, which errors name.
                Some(part) if source[part.content_range()] == *part.value => {
                    let parsed = parse_expression_range(source, part.content_range())?;
                    Ok(*parsed.into_syntax().body)
                }
                // Escaped or in parts: all of it is where the text is.
                _ => {
                    let parsed = parse_expression(text.value.to_str())?;
                    let mut parsed = *parsed.into_syntax().body;
                    relocate_expr(&mut parsed, text.range());
                    Ok::<_, ParseError>(parsed)
                }
            });
            let Some(Ok(parsed)) = parsed else {
                return self.syntax(argument, "what results are kept by");
            };
            by.push(parsed);
        }
        Ok(by)
    }

    /// The statements of a function: bind parameters, declare locals, run.
    fn function_body(
        &mut self,
        parameters: &Parameters,
        body: &[Stmt],
        scope: &Scope,
        name: &str,
    ) -> R {
        let context_manager = self.context_manager && self.frames.is_empty();
        let mut how = None;
        if scope.yields && !context_manager {
            let path = self.path.join(".");
            if self.is_eager(&path) {
                self.l.out.eager.insert(path);
                how = Some(Yields::AtOnce);
            } else if let Some(within) = body.iter().find_map(yields_within) {
                // Python runs what surrounds it when nobody asks any more.
                return self.syntax(within, "a yield in a with or a try with finally");
            } else {
                how = Some(Yields::Lazily);
            }
        }
        let mut code = self.enter(parameters, scope, name)?;
        let yields = how.is_some();
        // Of the function itself, not of one within.
        let kept = self.kept.take_if(|_| self.frames.len() == 1);
        if let Some(by) = &kept {
            if yields || context_manager {
                return self.syntax(&body[0], "kept results of a generator");
            }
            // One that another overrides has the same name and is another one.
            let module = &self.l.slice.modules[self.module].name;
            let function = format!("{module}#{}", body[0].range().start().to_u32());
            let first = self.first.clone().unwrap_or_default();
            // Another model that inherits the method has its own results.
            let Ok(model) = parse_expression(&format!("{first}._name")) else {
                return self.syntax(&body[0], "kept results without a record");
            };
            let mut key = self.expr(&model.into_syntax().body)?;
            for by in by {
                let _ = write!(key, ", {}", self.expr(by)?);
            }
            let _ = write!(
                code,
                "let kept = ({function:?}, rt::Value::tuple(vec![{key}]));\n\
                 ctx.remember(kept, || {{\n"
            );
        }
        if how == Some(Yields::Lazily) && self.frames.len() > 1 {
            // It may be called again, so it keeps what it has from around it.
            for n in scope.free() {
                if self.mode(&n).is_some() {
                    let _ = writeln!(code, "let l_{n} = l_{n}.clone();");
                }
            }
        }
        self.generator.push(how);
        code.push_str(match how {
            Some(Yields::AtOnce) => "let mut yielded: Vec<rt::Value> = Vec::new();\n",
            Some(Yields::Lazily) => "rt::lazy::generator(ctx, move |ctx, items| {\n",
            None => "",
        });
        let blocks = std::mem::take(&mut self.blocks);
        let handling = std::mem::take(&mut self.handling);
        let statements = if context_manager {
            self.part = Part::Entry;
            let statements = self.suspend(body, &[]);
            self.part = Part::Whole;
            statements.map(|s| format!("Ok(rt::context::generator(move |ctx| {{\n{s}}}))\n"))
        } else {
            self.block(body)
        };
        self.blocks = blocks;
        self.handling = handling;
        self.generator.pop();
        self.frames.pop();
        code.push_str(&statements?);
        code.push_str(if context_manager {
            ""
        } else {
            match how {
                Some(Yields::AtOnce) => "Ok(rt::generator(yielded))\n",
                Some(Yields::Lazily) => "Ok(())\n})\n",
                None => "Ok(rt::Value::None)\n",
            }
        });
        if kept.is_some() {
            code.push_str("})\n");
        }
        Ok(code)
    }

    /// Push the frame of a function and bind its parameters and locals.
    fn enter(&mut self, parameters: &Parameters, scope: &Scope, name: &str) -> R {
        let mut code = String::new();
        let _ = writeln!(code, "let mut p = rt::Params::new({}, args);", string(name));
        // Defaults are evaluated where the function is defined; only literals
        // are accepted, for which the place makes no difference.
        let mut bind = |body: &mut Self,
                        p: &ruff_python_ast::ParameterWithDefault,
                        only: bool|
         -> R<()> {
            let n = p.name().as_str();
            let default =
                p.default()
                    .map(|d| match body.defaults.get(&d.range().start().to_u32()) {
                        Some(made) => Ok(format!("{made}.clone()")),
                        None => body.literal(d),
                    });
            let default = default.transpose()?;
            let get = match (only, default) {
                (false, None) => format!("p.required({n:?})?"),
                (false, Some(d)) => format!("p.optional({n:?})?.unwrap_or({d})"),
                (true, None) => format!(
                    "p.keyword_only({n:?}).ok_or_else(|| rt::Exc::type_error(\"missing keyword-only argument: {n}\"))?"
                ),
                (true, Some(d)) => format!("p.keyword_only({n:?}).unwrap_or({d})"),
            };
            let _ = writeln!(code, "let mut l_{n} = {get};");
            Ok(())
        };
        for p in parameters.posonlyargs.iter().chain(&parameters.args) {
            bind(self, p, false)?;
        }
        let kwonly = parameters.kwonlyargs.clone();
        if !kwonly.is_empty() {
            for p in &kwonly {
                bind(self, p, true)?;
            }
        }
        if let Some(v) = &parameters.vararg {
            let _ = writeln!(code, "let mut l_{} = p.varargs();", v.name);
        }
        if let Some(v) = &parameters.kwarg {
            let _ = writeln!(code, "let mut l_{} = p.kwargs()?;", v.name);
        }
        code.push_str("p.finish()?;\n");
        let mut locals = BTreeMap::new();
        for p in parameters {
            let n = p.name().to_string();
            if scope.captured.contains(&n) {
                let _ = writeln!(code, "let l_{n} = rt::Cell::new(l_{n});");
                locals.insert(n, Mode::Cell);
            } else {
                locals.insert(n, Mode::Plain);
            }
        }
        for n in &scope.bound {
            if locals.contains_key(n) {
                continue;
            }
            let mode = declare(&mut code, n, scope);
            locals.insert(n.clone(), mode);
        }
        self.frames.push(Frame {
            locals,
            function: true,
            imports: self.imported_names(scope),
        });
        Ok(code)
    }

    /// The defaults of a nested function that are no literals, evaluated here,
    /// where Python evaluates them: once, when the function is defined. Each
    /// call that leaves the parameter out gets that value.
    fn defaults_here(&mut self, parameters: &Parameters) -> R {
        // A function of a module or a class is defined once, by nothing that
        // runs, so its defaults stay literals.
        if self.frames.is_empty() {
            return Ok(String::new());
        }
        let mut code = String::new();
        let all = parameters.posonlyargs.iter().chain(&parameters.args);
        for parameter in all.chain(&parameters.kwonlyargs) {
            let Some(default) = parameter.default() else {
                continue;
            };
            let plain = matches!(
                default,
                Expr::NoneLiteral(_)
                    | Expr::BooleanLiteral(_)
                    | Expr::NumberLiteral(_)
                    | Expr::StringLiteral(_)
            );
            if plain {
                continue;
            }
            let made = self.temp("default");
            let _ = writeln!(code, "let {made} = {};", self.expr(default)?);
            self.defaults.insert(default.range().start().to_u32(), made);
        }
        Ok(code)
    }

    /// A closure value over the variables a nested function takes from here.
    fn closure(&mut self, name: &str, scope: &Scope, body: R) -> R {
        let body = body?;
        let mut code = String::from("{\n");
        for n in scope.free() {
            if self.mode(&n).is_some() {
                let _ = writeln!(code, "let l_{n} = l_{n}.clone();");
            }
        }
        let _ = write!(
            code,
            "rt::func({}, move |ctx, args| {{\n{body}}})\n}}",
            string(name)
        );
        Ok(code)
    }

    /// A value that is made once, for the default `e`.
    fn kept(&self, e: &Expr, made: &str) -> String {
        let module = &self.l.slice.modules[self.module].name;
        let key = format!("{module}#{}", e.range().start().to_u32());
        format!("ctx.global({key:?}, |ctx| Ok({made}))?")
    }

    /// A literal whose value does not depend on when it is evaluated and that
    /// nothing can change. So is a lambda that takes nothing from outside, as a
    /// default of a function that is defined once.
    fn literal(&mut self, e: &Expr) -> R {
        match e {
            // What the class has at this point, for a function in it.
            Expr::Name(n) if self.frames.is_empty() && self.class_has(&n.id).is_some() => {
                let unit = self
                    .class_has(&n.id)
                    .map(|(class, name)| Unit::Member { class, name });
                let Some(unit) = unit else {
                    return self.syntax(e, "a parameter default that is not a literal");
                };
                let ident = self.l.rust_ident(&unit);
                self.l.enqueue(unit);
                Ok(format!("self::{ident}(ctx, rt::Args::new())?"))
            }
            // A class, a function, or what a module or a class has once.
            Expr::Name(_) | Expr::Attribute(_)
                if self.frames.is_empty() && self.is_of_the_program(e) =>
            {
                self.expr(e)
            }
            Expr::Lambda(l)
                if self.frames.is_empty()
                    && Scope::lambda(l.parameters.as_deref(), &l.body)
                        .free()
                        .is_empty() =>
            {
                // It is no part of the function whose parameter it is for.
                let context_manager = std::mem::take(&mut self.context_manager);
                let receiver = self.receiver.take();
                let lambda = self.expr(e);
                self.context_manager = context_manager;
                self.receiver = receiver;
                // Every call gets the same function.
                Ok(format!(
                    "{{ thread_local!(static DEFAULT: rt::Value = {}); DEFAULT.with(Clone::clone) }}",
                    lambda?
                ))
            }
            Expr::NoneLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::StringLiteral(_) => self.constant(e),
            Expr::BytesLiteral(_) => self.bytes(e),
            Expr::UnaryOp(u)
                if u.op == UnaryOp::USub && matches!(&*u.operand, Expr::NumberLiteral(_)) =>
            {
                Ok(format!("rt::ops::neg(&{})?", self.constant(&u.operand)?))
            }
            Expr::Tuple(t) => {
                let parts: Vec<_> = t
                    .elts
                    .iter()
                    .map(|e| self.literal(e))
                    .collect::<Result<_, _>>()?;
                // Every call gets the same one.
                let made = format!("rt::Value::tuple(vec![{}])", parts.join(", "));
                Ok(self.kept(e, &made))
            }
            // One that is empty at the first call, and that every call gets.
            Expr::Dict(d) if d.items.is_empty() => {
                Ok(self.kept(e, "rt::Value::dict(rt::Dict::default())"))
            }
            Expr::List(l) if l.elts.is_empty() => Ok(self.kept(e, "rt::Value::list(Vec::new())")),
            _ => self.syntax(e, "a parameter default that is not a literal"),
        }
    }

    /// A bytes literal, which is the same object each time it is come to.
    fn bytes(&self, e: &Expr) -> R {
        let module = &self.l.slice.modules[self.module].name;
        let key = format!("{module}#{}", e.range().start().to_u32());
        Ok(format!(
            "ctx.global({key:?}, |_| Ok({}))?",
            self.constant(e)?
        ))
    }

    /// A literal, or a tuple or a list of such that is made anew each time,
    /// as `(False, [])` is, or an empty dictionary: nothing in it can show when
    /// it was made.
    fn display(&mut self, e: &Expr) -> R {
        let made = |this: &mut Self, elts: &[Expr]| -> R {
            let parts: Vec<_> = elts
                .iter()
                .map(|e| this.display(e))
                .collect::<Result<_, _>>()?;
            Ok(parts.join(", "))
        };
        match e {
            Expr::List(l) => Ok(format!("rt::Value::list(vec![{}])", made(self, &l.elts)?)),
            Expr::Dict(d) if d.is_empty() => self.expr(e),
            // One without a list anywhere in it is the same one each time.
            Expr::Tuple(t) if t.elts.iter().any(has_a_list) => {
                Ok(format!("rt::Value::tuple(vec![{}])", made(self, &t.elts)?))
            }
            _ => self.literal(e),
        }
    }

    fn constant(&self, e: &Expr) -> R {
        Ok(match e {
            Expr::NoneLiteral(_) => NONE.into(),
            Expr::BooleanLiteral(b) => if b.value { TRUE } else { FALSE }.into(),
            Expr::StringLiteral(s) => format!("rt::Value::str({})", string(s.value.to_str())),
            Expr::BytesLiteral(b) => {
                let bytes: Vec<String> = b.value.bytes().map(|byte| byte.to_string()).collect();
                format!(
                    "rt::Value::Bytes(std::rc::Rc::<[u8]>::from(&[{}][..]))",
                    bytes.join(", ")
                )
            }
            Expr::NumberLiteral(n) => match &n.value {
                Number::Int(i) => match i.as_i64() {
                    Some(i) => format!("rt::Value::Int({i})"),
                    None => return self.syntax(e, "an integer beyond 64 bits"),
                },
                Number::Float(f) => float(*f),
                Number::Complex { .. } => return self.syntax(e, "a complex number"),
            },
            _ => return self.syntax(e, "a literal"),
        })
    }

    /// The attribute that a name means in the body of the class around this
    /// function.
    fn class_has(&self, name: &str) -> Option<(String, String)> {
        let class = self.within.clone()?;
        let name = mangled(&class, name);
        let of = self.l.slice.classes.get(&class)?;
        // Which of several it has here is not kept.
        let member = of
            .members
            .get(&name)
            .filter(|_| !of.rebound.contains(&name))?;
        (member.bind == Bind::Value).then_some((class, name))
    }

    /// Whether a name, or an attribute of a class, always means the same.
    fn is_of_the_program(&mut self, e: &Expr) -> bool {
        if let Some(name) = self.dotted(e) {
            return self.l.parent(&name).is_some() || self.l.resolve(&name).is_some();
        }
        let Expr::Attribute(a) = e else {
            return false;
        };
        let class = self
            .dotted(&a.value)
            .and_then(|name| self.l.class_named(&name));
        class.is_some_and(|class| {
            let slice = self.l.slice;
            slice.plain_lineage(&class).0.iter().any(|of| {
                let member = slice.classes.get(of).map(|of| &of.members);
                member.is_some_and(|m| {
                    m.get(a.attr.as_str())
                        .is_some_and(|m| m.bind == Bind::Value)
                })
            })
        })
    }

    // ── names ─────────────────────────────────────────────────────────────

    fn mode(&self, name: &str) -> Option<Mode> {
        self.frames
            .iter()
            .rev()
            .find_map(|f| {
                if f.imports.contains_key(name) {
                    return Some(None);
                }
                f.locals.get(name).map(|mode| Some(*mode))
            })
            .flatten()
    }

    /// The qualified name an expression spells through imports, when its root
    /// is no local.
    fn dotted(&self, e: &Expr) -> Option<String> {
        match e {
            Expr::Name(n) => {
                let name = n.id.as_str();
                if self.mode(name).is_some() {
                    return None;
                }
                let mut frames = self.frames.iter().rev();
                if let Some(imported) = frames.find_map(|f| f.imports.get(name)) {
                    return Some(imported.clone());
                }
                let module = &self.l.slice.modules[self.module];
                // A name the module binds in a way this compiler does not
                // follow is still the module's, and no builtin.
                if module.binds(name) && !module.imports.contains_key(name) {
                    return Some(format!("{}.{name}", module.name));
                }
                Some(
                    module
                        .imports
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| name.to_owned()),
                )
            }
            // An attribute of a constant is an attribute of its value.
            Expr::Attribute(a) => match &*a.value {
                Expr::Name(n)
                    if self.mode(n.id.as_str()).is_none()
                        && self.l.slice.modules[self.module]
                            .constant(n.id.as_str())
                            .is_some() =>
                {
                    None
                }
                base => {
                    let base = self.dotted(base)?;
                    // So is one of a class, of a primitive that is a value, and
                    // of what another module has once, as `email_re.findall` is.
                    let whole = format!("{base}.{}", a.attr);
                    // Unless the whole of it is a name too, as `datetime.min.time`.
                    let known = |name: String| polyfill::builtins::NAMES.contains(&&*name);
                    // Or the config says what that name means.
                    let given = |name: String| self.l.config.aliases.contains_key(&name);
                    if self
                        .l
                        .config
                        .names(&whole)
                        .any(|name| known(name.clone()) || given(name))
                    {
                        return Some(whole);
                    }
                    let mut names = self.l.config.names(&base);
                    if names.any(|name| polyfill::builtins::CONSTANTS.contains(&&*name))
                        || self.l.class_named(&base).is_some()
                        || self.l.is_a_constant(&base)
                    {
                        return None;
                    }
                    Some(whole)
                }
            },
            _ => None,
        }
    }

    /// Keep the text that `_()` is given, and answer in which module.
    fn term(&mut self, given: &Arguments) -> String {
        let module = self.l.slice.modules[self.module].name.clone();
        if let Some(Expr::StringLiteral(text)) = given.args.first() {
            let term = (module.clone(), text.value.to_str().to_owned());
            self.l.out.terms.insert(term);
        }
        module
    }

    /// A local of the innermost function, which may be unbound.
    fn peek(&self, name: &str) -> String {
        let at = self.frames.iter().rposition(|frame| frame.function);
        let mut own = self.frames[at.unwrap_or(0)..].iter().rev();
        match own.find_map(|frame| frame.locals.get(name)) {
            Some(Mode::Plain) => format!("l_{name}.clone()"),
            Some(Mode::Cell) => format!("l_{name}.get({name:?}).unwrap_or(rt::Value::Unbound)"),
            None => "rt::Value::Unbound".into(),
        }
    }

    fn load(&mut self, e: &Expr, name: &str) -> R {
        match self.mode(name) {
            Some(Mode::Cell) => Ok(format!("l_{name}.get({name:?})?")),
            Some(Mode::Plain) => Ok(format!("rt::call::load(&l_{name}, {name:?})?")),
            None => self.global(e),
        }
    }

    /// A name that is no local, as a value.
    fn global(&mut self, e: &Expr) -> R {
        let Some(qualified) = self.dotted(e) else {
            return self.syntax(e, "an expression as a name");
        };
        if qualified == "__name__" {
            let name = &self.l.slice.modules[self.module].name;
            return Ok(format!("rt::Value::str({name:?})"));
        }
        if self.l.parent(&qualified).is_some() {
            let kinds = self.kinds(std::slice::from_ref(&qualified));
            let others = kinds.iter().filter(|kind| **kind != qualified);
            let kinds: Vec<&String> = std::iter::once(&qualified).chain(others).collect();
            return Ok(format!("rt::Value::ErrorClass(&{kinds:?})"));
        }
        match self.l.resolve(&qualified) {
            Some(Target::Class(class)) => {
                let symbol = format!("{}::{class}", self.l.config.namespace);
                self.call_edge(Edge::Resolved, symbol, e.range());
                self.l.class(&class);
                Ok(format!("rt::class::named(ctx, {class:?})?"))
            }
            Some(Target::Primitive(p)) => Ok(format!("rt::Value::Builtin({p:?})")),
            Some(Target::Constant(c)) => Ok(format!("rt::builtins::constant({c:?})?")),
            Some(Target::Host(name)) => {
                self.host_edge(&name, e.range());
                Ok(format!(
                    "ctx.global({name:?}, |_| Ok(rt::func({name:?}, |ctx, args| ctx.host.function(ctx, {name:?}, args))))?"
                ))
            }
            Some(Target::Static(unit)) => {
                let (name, symbol) = (self.l.rust_ident(&unit), self.l.symbol(&unit));
                self.call_edge(Edge::Resolved, symbol, e.range());
                self.l.enqueue(unit);
                Ok(format!(
                    "ctx.global({qualified:?}, |_| Ok(rt::func({qualified:?}, |ctx, args| self::{name}(ctx, rt::call::on_class(args)))))?"
                ))
            }
            Some(Target::Unit(unit)) => {
                let (name, symbol) = (self.l.rust_ident(&unit), self.l.symbol(&unit));
                self.call_edge(Edge::Resolved, symbol, e.range());
                let is_constant = matches!(unit, Unit::Constant { .. });
                let import = self.import_first(&unit);
                self.l.enqueue(unit);
                Ok(if is_constant && !import.is_empty() {
                    format!("{{ {import} self::{name}(ctx)? }}")
                } else if is_constant {
                    format!("self::{name}(ctx)?")
                } else {
                    let read = format!(
                        "ctx.global({qualified:?}, |_| Ok(rt::func({qualified:?}, self::{name})))?"
                    );
                    match import.as_str() {
                        "" => read,
                        import => format!("{{ {import} {read} }}"),
                    }
                })
            }
            None => self.fail(e, Reason::UnknownName, qualified),
        }
    }

    /// The import of the module that a name is read from, when that does
    /// something.
    fn import_first(&mut self, unit: &Unit) -> String {
        let (Unit::Constant { module, .. } | Unit::Function { module, .. }) = unit else {
            return String::new();
        };
        if self.l.imported(*module).is_empty() {
            return String::new();
        }
        let import = Unit::Import { module: *module };
        let ident = self.l.rust_ident(&import);
        self.l.enqueue(import);
        format!("self::{ident}(ctx)?;")
    }

    fn store(&mut self, target: &Expr, value: &str) -> R {
        match target {
            Expr::Name(n) => Ok(self.store_name(n.id.as_str(), value)),
            Expr::Tuple(_) | Expr::List(_) => {
                let elts = match target {
                    Expr::Tuple(t) => &t.elts,
                    Expr::List(l) => &l.elts,
                    _ => return self.syntax(target, "this target"),
                };
                let parts = self.temp("u");
                let mut code = match elts.iter().position(Expr::is_starred_expr) {
                    None => format!(
                        "let mut {parts} = rt::ops::unpack(&{value}, {})?;\n",
                        elts.len()
                    ),
                    Some(at) => format!(
                        "let mut {parts} = rt::ops::unpack_starred(&{value}, {at}, {})?;\n",
                        elts.len() - at - 1
                    ),
                };
                for elt in elts {
                    let elt = match elt {
                        Expr::Starred(s) => &*s.value,
                        elt => elt,
                    };
                    let item = self.temp("i");
                    let _ = writeln!(
                        code,
                        "let {item} = {parts}.next().unwrap_or(rt::Value::None);"
                    );
                    code.push_str(&self.store(elt, &item)?);
                }
                Ok(code)
            }
            Expr::Subscript(s) => {
                if s.slice.is_slice_expr() {
                    return self.syntax(target, "assignment to a slice");
                }
                Ok(format!(
                    "rt::ops::setitem(ctx, &{}, {}, {value})?;\n",
                    self.expr(&s.value)?,
                    self.expr(&s.slice)?
                ))
            }
            Expr::Attribute(a) => {
                let name = self.stored(a.attr.as_str());
                self.l.name(&name);
                let of = self.expr(&a.value)?;
                let name = self.place(&name);
                Ok(format!(
                    "rt::ops::setattr(ctx, &{of}, &{name}, {value})?;\n"
                ))
            }
            _ => self.syntax(target, "this target"),
        }
    }

    fn store_name(&self, name: &str, value: &str) -> String {
        match self.mode(name) {
            Some(Mode::Cell) => format!("l_{name}.set({value});\n"),
            _ => format!("l_{name} = {value};\n"),
        }
    }

    // ── statements ────────────────────────────────────────────────────────

    fn block(&mut self, body: &[Stmt]) -> R {
        let mut code = String::new();
        for stmt in body {
            code.push_str(&self.stmt(stmt)?);
        }
        Ok(code)
    }

    fn stmt(&mut self, stmt: &Stmt) -> R {
        Ok(match stmt {
            Stmt::Pass(_) | Stmt::Nonlocal(_) => String::new(),
            // What it binds is known by name.
            Stmt::ImportFrom(from)
                if from.names.iter().all(|alias| {
                    let local = alias.asname.as_ref().unwrap_or(&alias.name);
                    let function = self.frames.iter().rev().find(|f| f.function);
                    function.is_some_and(|f| f.imports.contains_key(local.as_str()))
                }) =>
            {
                String::new()
            }
            Stmt::Expr(e) => match &*e.value {
                Expr::StringLiteral(_) => String::new(),
                Expr::Yield(y) if self.generator.last() == Some(&None) => {
                    if self.frames.len() > 1 || self.part != Part::Exit {
                        return self.syntax(stmt, "this yield of a context manager");
                    }
                    let value = self.yielded(y.value.as_deref())?;
                    format!("let _ = {value};\nreturn Err(rt::context::second_yield());\n")
                }
                Expr::Yield(y) => {
                    let v = self.yielded(y.value.as_deref())?;
                    match self.generator.last() {
                        Some(Some(Yields::Lazily)) => format!("items.give({v})?;\n"),
                        _ => format!("yielded.push({v});\n"),
                    }
                }
                Expr::YieldFrom(y) if matches!(self.generator.last(), Some(Some(_))) => {
                    let from = self.expr(&y.value)?;
                    match self.generator.last() {
                        Some(Some(Yields::Lazily)) => format!("items.give_all(&{from})?;\n"),
                        _ => format!("yielded.extend(rt::iter(&{from})?.collect()?);\n"),
                    }
                }
                value => format!("{};\n", self.expr(value)?),
            },
            Stmt::Return(r) => {
                if matches!(self.generator.last(), Some(Some(_))) {
                    if r.value.is_some() {
                        return self.syntax(stmt, "a value returned by a generator");
                    }
                    return Ok(self.leave_function(NONE));
                }
                let v = r
                    .value
                    .as_deref()
                    .map_or_else(|| Ok(NONE.into()), |v| self.expr(v))?;
                self.leave_function(&v)
            }
            Stmt::Assign(a) => {
                let value = self.expr(&a.value)?;
                if let [Expr::Name(n)] = a.targets.as_slice() {
                    return Ok(self.store_name(n.id.as_str(), &value));
                }
                let v = self.temp("v");
                let mut code = format!("{{\nlet {v} = {value};\n");
                for target in &a.targets {
                    code.push_str(&self.store(target, &format!("{v}.clone()"))?);
                }
                code + "}\n"
            }
            Stmt::AnnAssign(a) => match &a.value {
                Some(value) => {
                    let value = self.expr(value)?;
                    if let Expr::Name(n) = &*a.target {
                        return Ok(self.store_name(n.id.as_str(), &value));
                    }
                    // The value comes before the parts of its target.
                    let v = self.temp("v");
                    let store = self.store(&a.target, &v)?;
                    format!("{{\nlet {v} = {value};\n{store}}}\n")
                }
                None => String::new(),
            },
            Stmt::AugAssign(a) => self.aug_assign(&a.target, a.op, &a.value, stmt)?,
            Stmt::Delete(d) => {
                let mut code = String::new();
                for target in &d.targets {
                    match target {
                        Expr::Subscript(s) => {
                            let _ = writeln!(
                                code,
                                "rt::ops::delitem(&{}, &{})?;",
                                self.expr(&s.value)?,
                                self.expr(&s.slice)?
                            );
                        }
                        Expr::Name(n) => {
                            code.push_str(&self.store_name(n.id.as_str(), "rt::Value::Unbound"));
                        }
                        _ => return self.syntax(target, "del of an attribute"),
                    }
                }
                code
            }
            Stmt::If(i) => {
                let mut code = format!("if {} {{\n{}}}", self.cond(&i.test)?, self.block(&i.body)?);
                for clause in &i.elif_else_clauses {
                    match &clause.test {
                        Some(test) => {
                            let _ = writeln!(code, " else if {} {{", self.cond(test)?);
                        }
                        None => code.push_str(" else {\n"),
                    }
                    code.push_str(&self.block(&clause.body)?);
                    code.push('}');
                }
                code + "\n"
            }
            Stmt::For(f) => {
                if f.is_async {
                    return self.syntax(stmt, "async for");
                }
                let it = self.temp("it");
                let iter = self.expr(&f.iter)?;
                let item = self.temp("v");
                let target = self.store(&f.target, &item)?;
                let (flag, body) = self.loop_body(&f.body, !f.orelse.is_empty())?;
                let mut code = String::from("{\n");
                let _ = writeln!(code, "let mut {it} = rt::builtins::iterate(ctx, &{iter})?;");
                if let Some(flag) = &flag {
                    let _ = writeln!(code, "let mut {flag} = false;");
                }
                let _ = write!(
                    code,
                    "while let Some({item}) = {it}.next()? {{\n{target}{body}}}\n"
                );
                if let Some(flag) = &flag {
                    let _ = write!(code, "if !{flag} {{\n{}}}\n", self.block(&f.orelse)?);
                }
                code + "}\n"
            }
            Stmt::While(w) => {
                let cond = self.cond(&w.test)?;
                let (flag, body) = self.loop_body(&w.body, !w.orelse.is_empty())?;
                match flag {
                    None => format!("while {cond} {{\n{body}}}\n"),
                    Some(flag) => format!(
                        "{{\nlet mut {flag} = false;\nwhile {cond} {{\n{body}}}\nif !{flag} {{\n{}}}\n}}\n",
                        self.block(&w.orelse)?
                    ),
                }
            }
            Stmt::Break(_) => self.leave_loop(true),
            Stmt::Continue(_) => self.leave_loop(false),
            Stmt::Try(t) => self.try_stmt(t)?,
            Stmt::With(w) if !w.is_async => self.with_stmt(&w.items, &w.body)?,
            Stmt::FunctionDef(f) => {
                if f.is_async {
                    return self.syntax(stmt, "an async nested function");
                }
                // The decorators are made before the function, and called in
                // reverse.
                let (mut code, mut made) = (String::new(), Vec::new());
                for decorator in &f.decorator_list {
                    let by = self.temp("by");
                    let _ = writeln!(code, "let {by} = {};", self.expr(&decorator.expression)?);
                    made.push(by);
                }
                code.push_str(&self.defaults_here(&f.parameters)?);
                let scope = Scope::function(&f.parameters, &f.body);
                self.path.push(f.name.to_string());
                let body = self.function_body(&f.parameters, &f.body, &scope, f.name.as_str());
                self.path.pop();
                let mut closure = self.closure(f.name.as_str(), &scope, body)?;
                for by in made.iter().rev() {
                    closure =
                        format!("rt::call::call(ctx, &{by}, rt::Args::new().pos({closure}))?");
                }
                let store = self.store_name(f.name.as_str(), &closure);
                if code.is_empty() {
                    store
                } else {
                    format!("{{\n{code}{store}}}\n")
                }
            }
            Stmt::Raise(r) => {
                let Some(exc) = r.exc.as_deref() else {
                    return match self.handling.last() {
                        Some(e) => Ok(format!("return Err({e}.clone());\n")),
                        None => self.syntax(stmt, "a bare raise outside an except"),
                    };
                };
                // Nothing here reads the cause of an exception.
                let cause = match &r.cause {
                    Some(cause) => format!("let _ = {};\n", self.expr(cause)?),
                    None => String::new(),
                };
                let (class, args) = match exc {
                    Expr::Call(c) => (&*c.func, self.args(&c.arguments, false)?),
                    class => (class, "rt::Args::new()".into()),
                };
                let kind = self.dotted(class);
                if let (Some(kind), Expr::Call(c)) = (&kind, exc) {
                    self.message_of(kind, c)?;
                }
                match kind {
                    Some(kind) if self.l.parent(&kind).is_some() => {
                        format!(
                            "let e = rt::call::exception({kind:?}, &{args});\n{cause}return Err(e);\n"
                        )
                    }
                    Some(kind) => return self.fail(class, Reason::UnknownName, kind),
                    None => {
                        let value = self.expr(exc)?;
                        format!("let e = rt::call::raise(ctx, &{value});\n{cause}return Err(e);\n")
                    }
                }
            }
            Stmt::Assert(a) => {
                let cond = self.cond(&a.test)?;
                let message = match &a.msg {
                    Some(m) => self.expr(m)?,
                    None => "rt::Value::str(\"\")".into(),
                };
                format!(
                    "if !({cond}) {{\nreturn Err(rt::call::exception(\"AssertionError\", &rt::Args::new().pos({message})));\n}}\n"
                )
            }
            Stmt::Match(m) => self.match_stmt(m)?,
            other => return self.syntax(other, stmt_kind(other)),
        })
    }

    fn loop_body(&mut self, body: &[Stmt], has_else: bool) -> R<(Option<String>, String)> {
        let broke = has_else.then(|| self.temp("broke"));
        self.blocks.push(Block::Loop {
            broke: broke.clone(),
        });
        let code = self.block(body);
        self.blocks.pop();
        Ok((broke, code?))
    }

    /// `return value`. Within a `try` this only leaves its statements, and the
    /// `try` returns for them.
    fn leave_function(&self, value: &str) -> String {
        let own = self.frames.len() == 1;
        if self.blocks.iter().any(|b| matches!(b, Block::Try)) {
            format!("return Ok(rt::Flow::Return({value}));\n")
        } else if own && self.part == Part::Entry {
            format!("return Ok(rt::context::Entry::Left(rt::Flow::Return({value})));\n")
        } else if own && self.part == Part::Exit {
            format!("return Ok(rt::Flow::Return({value}));\n")
        } else if let Some(Some(how)) = self.generator.last() {
            match how {
                Yields::AtOnce => "return Ok(rt::generator(yielded));\n".into(),
                Yields::Lazily => "return Ok(());\n".into(),
            }
        } else {
            format!("return Ok({value});\n")
        }
    }

    /// `break` or `continue`, of a loop that may be outside the current `try`.
    fn leave_loop(&self, stop: bool) -> String {
        let (word, flow) = if stop {
            ("break", "Break")
        } else {
            ("continue", "Continue")
        };
        match self.blocks.last() {
            Some(Block::Try) => format!("return Ok(rt::Flow::{flow});\n"),
            Some(Block::Loop { broke: Some(flag) }) if stop => {
                format!("{flag} = true;\nbreak;\n")
            }
            _ => format!("{word};\n"),
        }
    }

    /// What an expression statement `yield value` yields.
    fn yielded(&mut self, value: Option<&Expr>) -> R {
        value.map_or_else(|| Ok(NONE.into()), |v| self.expr(v))
    }

    /// The arms for how the closure of some statements was left, except for an
    /// error.
    fn flow_arms(&mut self, next: &str) -> String {
        let value = self.temp("v");
        let mut code = format!(
            "Ok(rt::Flow::Next) => {{\n{next}}}\nOk(rt::Flow::Return({value})) => {{\n{}}}\n",
            self.leave_function(&value),
        );
        if self.blocks.iter().any(|b| matches!(b, Block::Loop { .. })) {
            let _ = write!(
                code,
                "Ok(rt::Flow::Break) => {{\n{}}}\nOk(rt::Flow::Continue) => {{\n{}}}\n",
                self.leave_loop(true),
                self.leave_loop(false),
            );
        } else {
            code.push_str("Ok(rt::Flow::Break | rt::Flow::Continue) => {}\n");
        }
        code
    }

    /// Statements as a closure that is called at once and says how it was left.
    fn enclosed(&mut self, lower: impl FnOnce(&mut Self) -> R) -> R {
        self.blocks.push(Block::Try);
        let body = lower(self);
        self.blocks.pop();
        Ok(format!(
            "{{ rt::call::pending()?; rt::call::settled((|| {{\n{}Ok(rt::Flow::Next)\n}})()) }}",
            body?
        ))
    }

    fn try_stmt(&mut self, t: &StmtTry) -> R {
        if t.is_star {
            return self.syntax(t, "except*");
        }
        if t.finalbody.is_empty() {
            return self.try_except(t);
        }
        // What `finally` does comes after everything else, however that ended.
        let inner = if t.handlers.is_empty() {
            self.enclosed(|body| body.block(&t.body))?
        } else {
            self.enclosed(|body| body.try_except(t))?
        };
        let flow = self.temp("flow");
        let last = self.finally(&t.finalbody, &flow)?;
        let (arms, error) = (self.flow_arms(""), self.temp("e"));
        Ok(format!(
            "{{\nlet {flow}: rt::R<rt::Flow> = {inner};\n{last}match {flow} {{\n{arms}Err({error}) => return Err({error}),\n}}\n}}\n"
        ))
    }

    /// The statements of a `finally`, after what it surrounds ended as `flow`.
    /// A bare `raise` there raises what is pending, or else what is handled
    /// around the `try`.
    fn finally(&mut self, stmts: &[Stmt], flow: &str) -> R {
        let around = match self.handling.last() {
            Some(error) => format!("{error}.clone()"),
            None => "rt::context::nothing_to_raise()".into(),
        };
        let pending = self.temp("pending");
        self.handling.push(pending.clone());
        let code = self.block(stmts);
        self.handling.pop();
        let code = code?;
        if !code.contains(&format!("{pending}.clone()")) {
            return Ok(code);
        }
        Ok(format!(
            "let {pending} = match &{flow} {{\nErr(e) => e.clone(),\nOk(_) => {around},\n}};\n{code}"
        ))
    }

    fn try_except(&mut self, t: &StmtTry) -> R {
        let body = self.enclosed(|body| body.block(&t.body))?;
        let flow = self.temp("flow");
        let mut code = format!("{{\nlet {flow}: rt::R<rt::Flow> = {body};\nmatch {flow} {{\n");
        // What the `else` raises is not caught here.
        let next = self.block(&t.orelse)?;
        code.push_str(&self.flow_arms(&next));
        let error = self.temp("e");
        for handler in &t.handlers {
            let (kinds, body) = self.handler(handler, &error)?;
            let _ = write!(
                code,
                "Err({error}) if matches!(&*{error}.kind, {kinds}) => {{\n{body}}}\n"
            );
        }
        let _ = write!(code, "Err({error}) => return Err({error}),\n}}\n}}\n");
        Ok(code)
    }

    /// The kinds an `except` clause catches and its statements.
    fn handler(
        &mut self,
        handler: &ruff_python_ast::ExceptHandler,
        error: &str,
    ) -> R<(String, String)> {
        let ruff_python_ast::ExceptHandler::ExceptHandler(h) = handler;
        let kinds = self.caught(h)?;
        self.handling.push(error.to_owned());
        let body = match &h.name {
            Some(name) => self.named_handler(name, &h.body, error),
            None => self.block(&h.body),
        };
        self.handling.pop();
        Ok((kinds, body?))
    }

    /// The statements of an `except ... as name`, after which the name is gone,
    /// however they were left.
    fn named_handler(&mut self, name: &str, body: &[Stmt], error: &str) -> R {
        let value = format!("rt::Value::Error(std::rc::Rc::new({error}.clone()))");
        let bind = self.store_name(name, &value);
        let body = self.enclosed(|this| this.block(body))?;
        let gone = self.store_name(name, "rt::Value::Unbound");
        let (flow, arms, raised) = (self.temp("flow"), self.flow_arms(""), self.temp("e"));
        Ok(format!(
            "{bind}let {flow}: rt::R<rt::Flow> = {body};\n{gone}match {flow} {{\n{arms}Err({raised}) => return Err({raised}),\n}}\n"
        ))
    }

    // ── context managers ──────────────────────────────────────────────────

    /// Enter the manager of one item of a `with`. The names of its exit and of
    /// its value follow the code.
    fn enter_item(&mut self, item: &WithItem) -> R<(String, String, String)> {
        let manager = self.expr(&item.context_expr)?;
        let (exit, value) = (self.temp("exit"), self.temp("v"));
        let code = format!(
            "let rt::context::Entered {{ value: {value}, exit: {exit} }} = rt::context::enter(ctx, &{manager})?;\n"
        );
        Ok((code, exit, value))
    }

    /// `as target`, which is a part of what the manager surrounds.
    fn bind_item(&mut self, item: &WithItem, value: &str) -> R {
        match item.optional_vars.as_deref() {
            Some(target) => self.store(target, &format!("{value}.clone()")),
            None => Ok(String::new()),
        }
    }

    fn with_stmt(&mut self, items: &[WithItem], body: &[Stmt]) -> R {
        let Some((item, others)) = items.split_first() else {
            return self.block(body);
        };
        let (enter, exit, value) = self.enter_item(item)?;
        let inner = self.enclosed(|this| {
            let bind = this.bind_item(item, &value)?;
            Ok(bind + &this.with_stmt(others, body)?)
        })?;
        let (flow, arms, error) = (self.temp("flow"), self.flow_arms(""), self.temp("e"));
        Ok(format!(
            "{{\n{enter}let {flow}: rt::R<rt::Flow> = {inner};\nmatch rt::context::leave(ctx, {exit}, {flow}) {{\n{arms}Err({error}) => return Err({error}),\n}}\n}}\n"
        ))
    }

    /// The entry of a context manager: statements up to a `yield`, which makes
    /// what comes after it a closure. `after` are the statements that follow
    /// these, innermost first.
    fn suspend(&mut self, stmts: &[Stmt], after: &[&[Stmt]]) -> R {
        let Some(at) = stmts.iter().position(yields) else {
            let code = self.block(stmts)?;
            return Ok(match after.split_first() {
                Some((next, after)) => code + &self.suspend(next, after)?,
                None => code + "return Ok(rt::context::Entry::Left(rt::Flow::Next));\n",
            });
        };
        let mut code = self.block(&stmts[..at])?;
        let mut later = vec![&stmts[at + 1..]];
        later.extend(after);
        match &stmts[at] {
            Stmt::Expr(e) if e.value.is_yield_expr() => {
                let Expr::Yield(y) = &*e.value else {
                    return self.syntax(e, "this yield of a context manager");
                };
                let value = self.yielded(y.value.as_deref())?;
                let resume = self.resume(&later)?;
                code.push_str(&self.suspended(
                    &value,
                    &format!("if let Some(thrown) = thrown {{ return Err(thrown); }}\n{resume}"),
                ));
            }
            Stmt::If(i) => {
                let (test, body) = (self.cond(&i.test)?, self.suspend(&i.body, &later)?);
                let _ = write!(code, "if {test} {{\n{body}}}");
                let mut open = true;
                for clause in &i.elif_else_clauses {
                    if let Some(test) = &clause.test {
                        let _ = writeln!(code, " else if {} {{", self.cond(test)?);
                    } else {
                        open = false;
                        code.push_str(" else {\n");
                    }
                    code.push_str(&self.suspend(&clause.body, &later)?);
                    code.push('}');
                }
                code.push('\n');
                if open {
                    code.push_str(&self.suspend(&stmts[at + 1..], after)?);
                }
            }
            Stmt::With(w) if !w.is_async => {
                code.push_str(&self.suspend_with(&w.items, &w.body, &later)?);
            }
            Stmt::Try(t) if !t.is_star && t.orelse.is_empty() => {
                let inner = self.suspend(&t.body, &[])?;
                let at = self.temp("at");
                // It may also end without a `yield`, and then goes on as usual.
                let before = self.finish_try(t, "done")? + &self.suspend(&[], &later)?;
                self.part = Part::Exit;
                let done = self.finish_try(t, &format!("{at}.resume(ctx, thrown)"));
                self.part = Part::Entry;
                let resume = done? + &self.resume(&later)?;
                let suspended = self.suspended(&format!("{at}.value.clone()"), &resume);
                let _ = write!(code, "{}{before}}}\n}};\n{suspended}", entered(&at, &inner));
            }
            stmt => return self.syntax(stmt, "this yield of a context manager"),
        }
        Ok(code)
    }

    /// `with` around a `yield`: the inner manager is left when this one is.
    fn suspend_with(&mut self, items: &[WithItem], body: &[Stmt], later: &[&[Stmt]]) -> R {
        let Some((item, others)) = items.split_first() else {
            return self.suspend(body, &[]);
        };
        let (enter, exit, value) = self.enter_item(item)?;
        let bind = self.bind_item(item, &value)?;
        let inner = self.suspend_with(others, body, &[])?;
        let (at, flow) = (self.temp("at"), self.temp("flow"));
        let before = self.suspend(&[], later)?;
        let resume = format!(
            "let {flow} = {at}.resume(ctx, thrown);\nif let rt::Flow::Return(v) = rt::context::leave(ctx, {exit}, {flow})? {{ return Ok(rt::Flow::Return(v)); }}\n{}",
            self.resume(later)?
        );
        let suspended = self.suspended(&format!("{at}.value.clone()"), &resume);
        Ok(format!(
            "{enter}{}if let rt::Flow::Return(v) = rt::context::leave(ctx, {exit}, done)? {{ return Ok(rt::context::Entry::Left(rt::Flow::Return(v))); }}\n{before}}}\n}};\n{suspended}",
            entered(&at, &(bind + &inner))
        ))
    }

    /// The handlers and the `finally` of a `try` around a `yield`, after its
    /// body ended as `done`.
    fn finish_try(&mut self, t: &StmtTry, done: &str) -> R {
        let (flow, error) = (self.temp("flow"), self.temp("e"));
        let mut code =
            format!("let {flow}: rt::R<rt::Flow> = {done};\nlet {flow} = match {flow} {{\n");
        for handler in &t.handlers {
            let mut kinds = String::new();
            let body = self.enclosed(|this| {
                let (caught, body) = this.handler(handler, &error)?;
                kinds = caught;
                Ok(body)
            })?;
            let _ = writeln!(
                code,
                "Err({error}) if matches!(&*{error}.kind, {kinds}) => {body},"
            );
        }
        let last = self.finally(&t.finalbody, &flow)?;
        let _ = write!(
            code,
            "{flow} => {flow},\n}};\n{last}match {flow} {{\n{}Err({error}) => return Err({error}),\n}}\n",
            self.flow_arms("")
        );
        Ok(code)
    }

    /// The exit of a context manager: the statements after its `yield`.
    fn resume(&mut self, later: &[&[Stmt]]) -> R {
        let part = std::mem::replace(&mut self.part, Part::Exit);
        let code: R<Vec<String>> = later.iter().map(|stmts| self.block(stmts)).collect();
        self.part = part;
        Ok(code?.concat() + "Ok(rt::Flow::Next)\n")
    }

    fn suspended(&self, value: &str, resume: &str) -> String {
        let locals = self.frames.iter().flat_map(|f| f.locals.keys());
        let mut cells = String::new();
        for n in locals {
            let _ = writeln!(cells, "let l_{n} = l_{n}.clone();");
        }
        format!(
            "return Ok(rt::context::Entry::At({{\nlet value = {value};\n{cells}rt::Suspended::new(value, move |ctx, thrown| {{\n{resume}}})\n}}));\n"
        )
    }

    /// The exceptions an `except` clause catches: each class it names and every
    /// known class derived from it. What Python itself would not have raised,
    /// `NotLoweredError` above all, is never among them.
    fn caught(&self, handler: &ExceptHandlerExceptHandler) -> R {
        let classes = match handler.type_.as_deref() {
            // `except:` catches what `except BaseException:` does.
            None => Vec::new(),
            Some(Expr::Tuple(t)) => t.elts.iter().collect(),
            Some(class) => vec![class],
        };
        let mut wanted = Vec::new();
        if handler.type_.is_none() {
            wanted.push("BaseException".to_owned());
        }
        for class in classes {
            match self.dotted(class) {
                Some(name) if self.l.parent(&name).is_some() => wanted.push(name),
                name => {
                    let what = name.unwrap_or_else(|| "exception".into());
                    return self.fail(class, Reason::UnknownName, what);
                }
            }
        }
        let kinds = self.kinds(&wanted);
        Ok(kinds
            .iter()
            .map(|kind| string(kind))
            .collect::<Vec<_>>()
            .join(" | "))
    }

    /// The classes of exceptions that are or derive from one of `wanted`.
    fn kinds(&self, wanted: &[String]) -> Vec<String> {
        let builtin = EXCEPTIONS.iter().map(|(name, _)| *name);
        let own = self.l.config.exceptions.keys().map(String::as_str);
        builtin
            .chain(own)
            .filter(|kind| {
                // A class derives from another in at most as many steps as
                // there are classes.
                let steps = EXCEPTIONS.len() + self.l.config.exceptions.len();
                std::iter::successors(Some(*kind), |k| self.l.parent(k))
                    .take(steps)
                    .any(|k| wanted.iter().any(|w| w == k))
            })
            .map(ToOwned::to_owned)
            .collect()
    }

    fn aug_assign(&mut self, target: &Expr, op: Operator, value: &Expr, stmt: &Stmt) -> R {
        let op = self.operator(op, stmt)?;
        match target {
            Expr::Name(n) => {
                let name = n.id.as_str();
                let (now, value) = (self.load(target, name)?, self.expr(value)?);
                Ok(self.store_name(name, &format!("rt::ops::inplace({op}, &{now}, &{value})?")))
            }
            Expr::Subscript(s) => {
                let (object, key, new) = (self.temp("o"), self.temp("k"), self.temp("v"));
                Ok(format!(
                    "{{\nlet {object} = {};\nlet {key} = {};\nlet {new} = rt::ops::inplace({op}, &rt::ops::getitem(ctx, &{object}, &{key})?, &{})?;\nrt::ops::setitem(ctx, &{object}, {key}, {new})?;\n}}\n",
                    self.expr(&s.value)?,
                    self.expr(&s.slice)?,
                    self.expr(value)?,
                ))
            }
            Expr::Attribute(a) => {
                let name = self.stored(a.attr.as_str());
                self.reach(&a.value, &name, a.range());
                let (object, new, attr) = (self.temp("o"), self.temp("v"), self.place(&name));
                Ok(format!(
                    "{{\nlet {object} = {};\nlet {new} = rt::ops::inplace({op}, &rt::ops::attr(ctx, &{object}, {attr})?, &{})?;\nrt::ops::setattr(ctx, &{object}, &{attr}, {new})?;\n}}\n",
                    self.expr(&a.value)?,
                    self.expr(value)?,
                ))
            }
            _ => self.syntax(target, "this target"),
        }
    }

    fn match_stmt(&mut self, m: &StmtMatch) -> R {
        let subject = self.temp("m");
        let given = self.expr(&m.subject)?;
        let (mut code, mut parts) = (String::new(), Vec::new());
        for (i, case) in m.cases.iter().enumerate() {
            // A name is bound once the whole pattern fits, and a guard reads it.
            let mut names = BTreeMap::new();
            let mut test = self.pattern(&case.pattern, &subject, &mut parts, &mut names)?;
            if !names.is_empty() {
                let bound: String = names
                    .iter()
                    .map(|(name, part)| self.store_name(name, &format!("{part}.clone()")))
                    .collect();
                test = format!("({test}) && {{ {} true }}", bound.trim_end());
            }
            parts.extend(names.into_values());
            if let Some(guard) = &case.guard {
                test = format!("({test}) && ({})", self.cond(guard)?);
            }
            let _ = write!(
                code,
                "{}if {test} {{\n{}}}",
                if i > 0 { " else " } else { "" },
                self.block(&case.body)?
            );
        }
        let parts = parts.iter().fold(String::new(), |all, part| {
            all + "let mut " + part + " = rt::Value::Unbound;\n"
        });
        Ok(format!("{{\nlet {subject} = {given};\n{parts}{code}\n}}\n"))
    }

    /// A pattern as a condition on `subject`. What it takes apart is kept in
    /// `parts`, and what it gives a name to in the part that `names` has.
    fn pattern(
        &mut self,
        pattern: &Pattern,
        subject: &str,
        parts: &mut Vec<String>,
        names: &mut BTreeMap<String, String>,
    ) -> R {
        let mut named = |this: &mut Self, name: &str| match names.get(name) {
            // Each part of an `|` binds the same names.
            Some(part) => part.clone(),
            None => {
                let part = this.temp("n");
                names.insert(name.to_owned(), part.clone());
                part
            }
        };
        Ok(match pattern {
            Pattern::MatchValue(v) => {
                format!("rt::ops::eq(&{subject}, &{})?", self.expr(&v.value)?)
            }
            Pattern::MatchSingleton(s) => {
                let value = match s.value {
                    Singleton::None => NONE,
                    Singleton::True => TRUE,
                    Singleton::False => FALSE,
                };
                format!("rt::ops::is(&{subject}, &{value})")
            }
            Pattern::MatchOr(o) => {
                let tests = o
                    .patterns
                    .iter()
                    .map(|p| self.pattern(p, subject, parts, names))
                    .collect::<R<Vec<_>>>()?;
                format!("({})", tests.join(" || "))
            }
            Pattern::MatchAs(a) => {
                let name = a.name.as_ref().map(|n| named(self, n.as_str()));
                let inner = match &a.pattern {
                    Some(p) => self.pattern(p, subject, parts, names)?,
                    None => "true".into(),
                };
                match name {
                    None => inner,
                    Some(part) => {
                        format!("({inner}) && {{ {part} = {subject}.clone(); true }}")
                    }
                }
            }
            Pattern::MatchSequence(s) => {
                let star = s.patterns.iter().position(Pattern::is_match_star);
                let mut taken = Vec::new();
                let mut tests = Vec::new();
                for p in &s.patterns {
                    let part = match p {
                        Pattern::MatchStar(star) => match &star.name {
                            Some(name) => named(self, name.as_str()),
                            None => "_".into(),
                        },
                        p => {
                            let part = self.temp("p");
                            parts.push(part.clone());
                            tests.push((p, part.clone()));
                            part
                        }
                    };
                    taken.push(part);
                }
                let (before, after) = match star {
                    Some(at) => (at, format!("Some({})", s.patterns.len() - at - 1)),
                    None => (s.patterns.len(), "None".into()),
                };
                let taken = taken.iter().fold(String::new(), |all, part| {
                    all + part + " = items.next().unwrap_or(rt::Value::None); "
                });
                let mut test = format!(
                    "match rt::ops::sequence(&{subject}, {before}, {after})? {{ Some(mut items) => {{ {taken}true }} None => false }}"
                );
                for (p, part) in tests {
                    let of_part = self.pattern(p, &part, parts, names)?;
                    let _ = write!(test, " && ({of_part})");
                }
                format!("({test})")
            }
            other => return self.syntax(other, "a structural pattern"),
        })
    }

    // ── expressions ───────────────────────────────────────────────────────

    fn operator(&self, op: Operator, at: &impl Ranged) -> R<&'static str> {
        Ok(match op {
            Operator::Add => "rt::ops::Op::Add",
            Operator::Sub => "rt::ops::Op::Sub",
            Operator::Mult => "rt::ops::Op::Mul",
            Operator::Div => "rt::ops::Op::Div",
            Operator::FloorDiv => "rt::ops::Op::FloorDiv",
            Operator::Mod => "rt::ops::Op::Mod",
            Operator::Pow => "rt::ops::Op::Pow",
            Operator::BitOr => "rt::ops::Op::BitOr",
            Operator::BitAnd => "rt::ops::Op::BitAnd",
            Operator::BitXor => "rt::ops::Op::BitXor",
            Operator::MatMult | Operator::LShift | Operator::RShift => {
                return self.syntax(at, "this operator");
            }
        })
    }

    /// An expression as a Rust `bool`.
    fn cond(&mut self, e: &Expr) -> R {
        Ok(match e {
            Expr::BooleanLiteral(b) => b.value.to_string(),
            Expr::UnaryOp(u) if u.op == UnaryOp::Not => format!("!({})", self.cond(&u.operand)?),
            Expr::BoolOp(b) => {
                let op = if b.op == ruff_python_ast::BoolOp::And {
                    " && "
                } else {
                    " || "
                };
                let parts = b
                    .values
                    .iter()
                    .map(|v| Ok(format!("({})", self.cond(v)?)))
                    .collect::<R<Vec<_>>>()?;
                format!("({})", parts.join(op))
            }
            Expr::Compare(c) => self.compare(c)?,
            e => format!("rt::ops::truth(&{})?", self.expr(e)?),
        })
    }

    fn compare(&mut self, c: &ExprCompare) -> R {
        let first = self.temp("c");
        let mut code = format!("{{ let {first} = {}; ", self.expr(&c.operands[0])?);
        let mut left = first;
        for (i, op) in c.ops.iter().enumerate() {
            let right = self.temp("c");
            let _ = write!(code, "let {right} = {}; ", self.expr(&c.operands[i + 1])?);
            let test = match op {
                CmpOp::Eq => format!("rt::ops::eq(&{left}, &{right})?"),
                CmpOp::NotEq => format!("!rt::ops::eq(&{left}, &{right})?"),
                CmpOp::Lt => format!("rt::ops::lt(&{left}, &{right})?"),
                CmpOp::LtE => format!("rt::ops::le(&{left}, &{right})?"),
                CmpOp::Gt => format!("rt::ops::gt(&{left}, &{right})?"),
                CmpOp::GtE => format!("rt::ops::ge(&{left}, &{right})?"),
                CmpOp::Is => format!("rt::ops::is(&{left}, &{right})"),
                CmpOp::IsNot => format!("!rt::ops::is(&{left}, &{right})"),
                CmpOp::In => format!("rt::ops::contains(ctx, &{right}, &{left})?"),
                CmpOp::NotIn => format!("!rt::ops::contains(ctx, &{right}, &{left})?"),
            };
            code.push_str(&test);
            if i + 1 < c.ops.len() {
                code.push_str(" && { ");
            }
            left = right;
        }
        code.push_str(&" }".repeat(c.ops.len()));
        Ok(code)
    }

    fn expr(&mut self, e: &Expr) -> R {
        Ok(match e {
            Expr::NoneLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::StringLiteral(_) => self.constant(e)?,
            Expr::BytesLiteral(_) => self.bytes(e)?,
            Expr::Name(n) => self.load(e, n.id.as_str())?,
            Expr::Attribute(a) => {
                if self.dotted(e).is_some() {
                    return self.global(e);
                }
                let name = &*self.stored(a.attr.as_str());
                let getter = format!("{name}{GETTER}");
                if let Expr::Call(inner) = &*a.value
                    && matches!(&*inner.func, Expr::Name(n) if n.id.as_str() == "super")
                    && self.mode("super").is_none()
                {
                    if self.within.is_some() {
                        return self.super_member(e, name, inner, None);
                    }
                    return self.super_call(e, &getter, inner, None);
                }
                let value = self.expr(&a.value)?;
                // A method read as a value is reached like a call of it.
                self.reach(&a.value, name, e.range());
                self.reach(&a.value, &getter, e.range());
                format!("rt::ops::attr(ctx, &{value}, {})?", self.place(name))
            }
            Expr::Call(c) => self.call(c)?,
            Expr::Subscript(s) => {
                let value = self.expr(&s.value)?;
                if let Expr::Slice(slice) = &*s.slice {
                    let mut bound = |b: &Option<Box<Expr>>| {
                        b.as_deref()
                            .map_or_else(|| Ok(NONE.into()), |b| self.expr(b))
                    };
                    let (lower, upper) = (bound(&slice.lower)?, bound(&slice.upper)?);
                    if slice.step.is_some() {
                        let step = bound(&slice.step)?;
                        return Ok(format!(
                            "rt::ops::slice_step(&{value}, &{lower}, &{upper}, &{step})?"
                        ));
                    }
                    return Ok(format!("rt::ops::slice(&{value}, &{lower}, &{upper})?"));
                }
                format!(
                    "rt::ops::getitem(ctx, &{value}, &{})?",
                    self.expr(&s.slice)?
                )
            }
            Expr::BinOp(b) => {
                let op = self.operator(b.op, e)?;
                format!(
                    "rt::ops::binary({op}, &{}, &{})?",
                    self.expr(&b.left)?,
                    self.expr(&b.right)?
                )
            }
            Expr::UnaryOp(u) => match u.op {
                UnaryOp::Not => format!("rt::Value::Bool({})", self.cond(e)?),
                UnaryOp::USub => format!("rt::ops::neg(&{})?", self.expr(&u.operand)?),
                UnaryOp::Invert => format!("rt::ops::invert(&{})?", self.expr(&u.operand)?),
                UnaryOp::UAdd => return self.syntax(e, "this unary operator"),
            },
            Expr::BoolOp(b) => {
                let and = b.op == ruff_python_ast::BoolOp::And;
                let mut code = String::new();
                let (last, init) = b.values.split_last().map_or((e, &[][..]), |(l, i)| (l, i));
                for value in init {
                    let v = self.temp("b");
                    let _ = write!(
                        code,
                        "{{ let {v} = {}; if {}rt::ops::truth(&{v})? {{ {v} }} else ",
                        self.expr(value)?,
                        if and { "!" } else { "" }
                    );
                }
                let _ = write!(code, "{{ {} }}", self.expr(last)?);
                code + &" }".repeat(init.len())
            }
            Expr::Compare(c) => format!("rt::Value::Bool({})", self.compare(c)?),
            Expr::If(i) => format!(
                "if {} {{ {} }} else {{ {} }}",
                self.cond(&i.test)?,
                self.expr(&i.body)?,
                self.expr(&i.orelse)?
            ),
            Expr::Named(n) => {
                let value = self.expr(&n.value)?;
                let v = self.temp("w");
                format!(
                    "{{ let {v} = {value}; {}{v} }}",
                    self.store(&n.target, &format!("{v}.clone()"))?
                )
            }
            Expr::Tuple(t) => format!("rt::Value::tuple({})", self.vec(&t.elts)?),
            Expr::List(l) => format!("rt::Value::list({})", self.vec(&l.elts)?),
            Expr::Set(s) => {
                // Three constants or more are one constant to CPython, which
                // every new set is made from.
                let make = if s.elts.len() >= 3 && s.elts.iter().all(folds_to_a_constant) {
                    "display"
                } else {
                    "collect"
                };
                format!("rt::Value::set(rt::Set::{make}({})?)", self.vec(&s.elts)?)
            }
            Expr::Dict(d) => {
                let name = self.temp("d");
                let mut code = format!("{{ let mut {name} = rt::Dict::default(); ");
                for item in &d.items {
                    let _ = match &item.key {
                        Some(key) => write!(
                            code,
                            "{name}.insert({}, {})?; ",
                            self.expr(key)?,
                            self.expr(&item.value)?
                        ),
                        None => write!(
                            code,
                            "rt::ops::update(&mut {name}, &{})?; ",
                            self.expr(&item.value)?
                        ),
                    };
                }
                format!("{code}rt::Value::dict({name}) }}")
            }
            Expr::ListComp(c) => self.collected(&c.elt, &c.generators, "rt::Value::list(", ")")?,
            Expr::SetComp(c) => self.collected(
                &c.elt,
                &c.generators,
                "rt::Value::set(rt::Set::collect(",
                ")?)",
            )?,
            Expr::DictComp(c) => {
                let Some(key) = c.key.as_deref() else {
                    return self.syntax(e, "a comprehension of mappings");
                };
                let name = self.temp("d");
                let body = self.comprehension(&[key, &c.value], &c.generators, |parts| {
                    format!("{name}.insert({}, {})?;", parts[0], parts[1])
                })?;
                format!(
                    "{{ let mut {name} = rt::Dict::default(); {body} rt::Value::dict({name}) }}"
                )
            }
            Expr::Lambda(l) => {
                let scope = Scope::lambda(l.parameters.as_deref(), &l.body);
                let empty = Parameters::default();
                let parameters = l.parameters.as_deref().unwrap_or(&empty);
                let defaults = self.defaults_here(parameters)?;
                let mut code = self.enter(parameters, &scope, "<lambda>")?;
                let value = self.expr(&l.body);
                self.frames.pop();
                let _ = writeln!(code, "Ok({})", value?);
                let closure = self.closure("<lambda>", &scope, Ok(code))?;
                if defaults.is_empty() {
                    closure
                } else {
                    format!("{{\n{defaults}{closure}}}")
                }
            }
            Expr::FString(f) => {
                let mut parts = Vec::new();
                for part in &f.value {
                    match part {
                        FStringPartRef::Literal(l) => {
                            parts.push(format!("{}.to_string()", string(l.as_str())));
                        }
                        FStringPartRef::FString(f) => {
                            self.interpolated(f.elements.iter(), &mut parts)?;
                        }
                    }
                }
                format!("rt::Value::str([{}].concat())", parts.join(", "))
            }
            Expr::Generator(g) => {
                let path = self.generator_path();
                if !self.is_eager(&path) {
                    return self.fail(e, Reason::Generator, path);
                }
                self.l.out.eager.insert(path);
                self.collected(&g.elt, &g.generators, "rt::generator(", ")")?
            }
            other => return self.syntax(other, expr_kind(other)),
        })
    }

    /// What the generator expressions here are called.
    fn generator_path(&self) -> String {
        format!("{}.<genexpr>", self.path.join("."))
    }

    /// Whether a generator may run to its end before what takes its items starts.
    fn is_eager(&self, path: &str) -> bool {
        self.l.config.generators.eager.contains_key(path)
    }

    fn interpolated<'e>(
        &mut self,
        elements: impl Iterator<Item = &'e InterpolatedStringElement>,
        parts: &mut Vec<String>,
    ) -> R<()> {
        for element in elements {
            match element {
                InterpolatedStringElement::Literal(l) => {
                    parts.push(format!("{}.to_string()", string(&l.value)));
                }
                InterpolatedStringElement::Interpolation(i) => {
                    if i.debug_text.is_some() {
                        return self.syntax(i, "an f-string with =");
                    }
                    let value = self.expr(&i.expression)?;
                    let value = match i.conversion {
                        ConversionFlag::None => value,
                        ConversionFlag::Str => {
                            format!("rt::Value::str(rt::format::text(&{value})?)")
                        }
                        ConversionFlag::Repr => {
                            format!("rt::Value::str(rt::format::shown(&{value})?)")
                        }
                        ConversionFlag::Ascii => return self.syntax(i, "the conversion !a"),
                    };
                    let mut spec = Vec::new();
                    if let Some(s) = &i.format_spec {
                        self.interpolated(s.elements.iter(), &mut spec)?;
                    }
                    parts.push(if spec.is_empty() {
                        format!("rt::format::text(&{value})?")
                    } else {
                        // Python evaluates the value before its specification.
                        format!(
                            "{{ let v = {value}; rt::format::format(&v, &[{}].concat())? }}",
                            spec.join(", ")
                        )
                    });
                }
            }
        }
        Ok(())
    }

    /// Items of a display as a `Vec`.
    fn vec(&mut self, elts: &[Expr]) -> R {
        if !elts.iter().any(Expr::is_starred_expr) {
            let items = elts.iter().map(|e| self.expr(e)).collect::<R<Vec<_>>>()?;
            return Ok(format!("vec![{}]", items.join(", ")));
        }
        let name = self.temp("x");
        let mut code = format!("{{ let mut {name}: Vec<rt::Value> = Vec::new(); ");
        for e in elts {
            let _ = match e {
                Expr::Starred(s) => write!(
                    code,
                    "{name}.extend(rt::iter(&{})?.collect()?); ",
                    self.expr(&s.value)?
                ),
                e => write!(code, "{name}.push({}); ", self.expr(e)?),
            };
        }
        Ok(format!("{code}{name} }}"))
    }

    fn collected(
        &mut self,
        elt: &Expr,
        generators: &[Comprehension],
        open: &str,
        close: &str,
    ) -> R {
        let name = self.temp("x");
        let body = self.comprehension(&[elt], generators, |parts| {
            format!("{name}.push({});", parts[0])
        })?;
        Ok(format!(
            "{{ let mut {name}: Vec<rt::Value> = Vec::new(); {body} {open}{name}{close} }}"
        ))
    }

    /// The nested loops of a comprehension around what `emit` makes of its
    /// elements. Its variables are its own.
    fn comprehension(
        &mut self,
        elements: &[&Expr],
        generators: &[Comprehension],
        emit: impl Fn(&[String]) -> String,
    ) -> R {
        let Some((first, _)) = generators.split_first() else {
            return Ok(String::new());
        };
        // The first iterable belongs to the enclosing scope.
        let outer = self.expr(&first.iter)?;
        let scope = Scope::comprehension(elements, generators);
        let it = self.temp("it");
        let mut code = format!("let mut {it} = rt::builtins::iterate(ctx, &{outer})?; ");
        let mut locals = BTreeMap::new();
        for n in &scope.bound {
            let mode = declare(&mut code, n, &scope);
            locals.insert(n.clone(), mode);
        }
        self.frames.push(Frame {
            locals,
            function: false,
            imports: BTreeMap::new(),
        });
        let inner = self.comprehension_loops(elements, generators, &it, emit);
        self.frames.pop();
        Ok(code + &inner?)
    }

    fn comprehension_loops(
        &mut self,
        elements: &[&Expr],
        generators: &[Comprehension],
        first: &str,
        emit: impl Fn(&[String]) -> String,
    ) -> R {
        let mut code = String::new();
        let mut close = 0;
        for (i, g) in generators.iter().enumerate() {
            if g.is_async {
                return self.syntax(g, "async for");
            }
            let it = if i == 0 {
                first.to_owned()
            } else {
                let it = self.temp("it");
                let _ = write!(
                    code,
                    "let mut {it} = rt::builtins::iterate(ctx, &{})?; ",
                    self.expr(&g.iter)?
                );
                it
            };
            let item = self.temp("v");
            let _ = write!(
                code,
                "while let Some({item}) = {it}.next()? {{ {}",
                self.store(&g.target, &item)?
            );
            close += 1;
            for test in &g.ifs {
                let _ = write!(code, "if {} {{ ", self.cond(test)?);
                close += 1;
            }
        }
        let parts = elements
            .iter()
            .map(|e| self.expr(e))
            .collect::<R<Vec<_>>>()?;
        code.push_str(&emit(&parts));
        code.push_str(&" }".repeat(close));
        Ok(code)
    }

    // ── calls ─────────────────────────────────────────────────────────────

    /// Arguments in source order. With `collect`, a generator expression is
    /// read to its end first.
    fn args(&mut self, arguments: &Arguments, collect: bool) -> R {
        let mut code = String::from("rt::Args::new()");
        for argument in arguments.iter_source_order() {
            let _ = match argument {
                ArgOrKeyword::Arg(Expr::Starred(s)) => {
                    write!(code, ".star(&{})?", self.expr(&s.value)?)
                }
                ArgOrKeyword::Arg(Expr::Generator(g)) if collect => {
                    write!(
                        code,
                        ".pos({})",
                        self.collected(&g.elt, &g.generators, "rt::Value::list(", ")")?
                    )
                }
                ArgOrKeyword::Arg(e) => write!(code, ".pos({})", self.expr(e)?),
                ArgOrKeyword::Keyword(k) => match &k.arg {
                    Some(name) => write!(
                        code,
                        ".kw({}, {})",
                        string(name.as_str()),
                        self.expr(&k.value)?
                    ),
                    None => write!(code, ".star_kw(&{})?", self.expr(&k.value)?),
                },
            };
        }
        Ok(code)
    }

    /// `any`, `all` and `next` of a generator expression stop at the item that
    /// decides them, so the loop does too.
    fn short_circuit(&mut self, name: &str, arguments: &Arguments) -> R<Option<String>> {
        let Some(Expr::Generator(g)) = arguments.args.first() else {
            return Ok(None);
        };
        if !arguments.keywords.is_empty() {
            return Ok(None);
        }
        let label = self.temp("'g");
        let mut first = String::new();
        let (emit, end): (Emit, String) = match (name, arguments.args.get(1)) {
            ("any", None) => {
                let l = label.clone();
                (
                    Box::new(move |p| {
                        format!("if rt::ops::truth(&{})? {{ break {l} {TRUE}; }}", p[0])
                    }),
                    FALSE.into(),
                )
            }
            ("all", None) => {
                let l = label.clone();
                (
                    Box::new(move |p| {
                        format!("if !rt::ops::truth(&{})? {{ break {l} {FALSE}; }}", p[0])
                    }),
                    TRUE.into(),
                )
            }
            ("next", default) => {
                let l = label.clone();
                // Python evaluates the default before it asks for an item, and
                // before that what the items come from, which has to be a name
                // here. Of a literal the order does not show.
                let end = match default {
                    Some(d) if is_display(d) => self.display(d)?,
                    Some(d) => {
                        let Some(Expr::Name(from)) = g.generators.first().map(|g| &g.iter) else {
                            return self.syntax(d, "a default beside what the items come from");
                        };
                        let from = self.expr(&Expr::Name(from.clone()))?;
                        let end = self.temp("d");
                        first = format!("rt::iter(&{from})?; let {end} = {};", self.expr(d)?);
                        end
                    }
                    None => "return Err(rt::Exc::new(\"StopIteration\", \"\"))".into(),
                };
                (Box::new(move |p| format!("break {l} {};", p[0])), end)
            }
            _ => return Ok(None),
        };
        let body = self.comprehension(&[&g.elt], &g.generators, emit)?;
        Ok(Some(format!("{label}: {{ {first} {body} {end} }}")))
    }

    /// `set(bytearray(x))`: whoever only takes the numbers in it has the same
    /// ones from `bytes(x)`, which is the object that there is here.
    fn of_a_bytearray(&mut self, name: &str, arguments: &Arguments) -> R<Option<String>> {
        let ([Expr::Call(inner)], []) = (&*arguments.args, &*arguments.keywords) else {
            return Ok(None);
        };
        let takes = matches!(
            name,
            "frozenset" | "set" | "list" | "tuple" | "sorted" | "sum"
        );
        let is_bytearray = |this: &mut Self| {
            let of = this.dotted(&inner.func).and_then(|q| this.l.resolve(&q));
            matches!(of, Some(Target::Primitive("bytearray")))
        };
        if !takes || !is_bytearray(self) {
            return Ok(None);
        }
        let args = self.args(&inner.arguments, false)?;
        Ok(Some(format!(
            "rt::builtins::call(ctx, {name:?}, rt::Args::new().pos(rt::builtins::call(ctx, \"bytes\", {args})?))?"
        )))
    }

    fn call(&mut self, c: &ExprCall) -> R {
        // `super().name(...)`
        if let Expr::Attribute(a) = &*c.func
            && let Expr::Call(inner) = &*a.value
            && let Expr::Name(n) = &*inner.func
            && n.id.as_str() == "super"
            && self.mode("super").is_none()
        {
            if self.within.is_some() {
                let name = self.stored(a.attr.as_str());
                return self.super_member(&c.func, &name, inner, Some(&c.arguments));
            }
            return self.super_call(&c.func, a.attr.as_str(), inner, Some(&c.arguments));
        }
        // A text that is translated when it is read. Odoo collects its terms by
        // that name too. A local of that name is another thing.
        if matches!(&*c.func, Expr::Name(n) if n.id.as_str() == "_lt") && self.mode("_lt").is_none()
        {
            self.term(&c.arguments);
        }
        if let Some(qualified) = self.dotted(&c.func) {
            // An exception that is made and not raised.
            if self.l.parent(&qualified).is_some() {
                self.message_of(&qualified, c)?;
                let args = self.args(&c.arguments, false)?;
                return Ok(format!(
                    "rt::Value::Error(std::rc::Rc::new(rt::call::exception({qualified:?}, &{args})))"
                ));
            }
            let Some(target) = self.l.resolve(&qualified) else {
                return self.fail(&*c.func, Reason::UnknownName, qualified);
            };
            return match target {
                Target::Primitive("odoo.translate") => {
                    let module = self.term(&c.arguments);
                    // Of a `self` that is no record.
                    self.l.name("env");
                    let locals = ["context", "kwargs", "self"].map(|name| self.peek(name));
                    let args = self.args(&c.arguments, false)?;
                    let locals = locals.join(", ");
                    Ok(format!(
                        "rt::translate::told(ctx, {module:?}, {args}, [{locals}])?"
                    ))
                }
                Target::Primitive(name) => {
                    if let Some(code) = self.short_circuit(name, &c.arguments)? {
                        return Ok(code);
                    }
                    if let Some(code) = self.of_a_bytearray(name, &c.arguments)? {
                        return Ok(code);
                    }
                    if let ("getattr", [object, name, ..]) = (name, &*c.arguments.args) {
                        self.reach_named(object, name, c);
                    }
                    let args = self.args(&c.arguments, CONSUMERS.contains(&name))?;
                    Ok(format!("rt::builtins::call(ctx, {name:?}, {args})?"))
                }
                // What the import made of it.
                Target::Unit(Unit::Function { module, name })
                    if self.l.imported(module).functions.contains(&name) =>
                {
                    let f = self.expr(&c.func)?;
                    let args = self.args(&c.arguments, false)?;
                    Ok(format!("rt::call::call(ctx, &{f}, {args})?"))
                }
                Target::Unit(unit @ Unit::Function { .. }) => {
                    let (name, symbol) = (self.l.rust_ident(&unit), self.l.symbol(&unit));
                    self.call_edge(Edge::Resolved, symbol, c.range());
                    let import = self.import_first(&unit);
                    self.l.enqueue(unit);
                    let args = self.args(&c.arguments, false)?;
                    Ok(if import.is_empty() {
                        format!("self::{name}(ctx, {args})?")
                    } else {
                        format!("{{ {import} self::{name}(ctx, {args})? }}")
                    })
                }
                Target::Static(unit) => {
                    let (name, symbol) = (self.l.rust_ident(&unit), self.l.symbol(&unit));
                    self.call_edge(Edge::Resolved, symbol, c.range());
                    self.l.enqueue(unit);
                    let args = self.args(&c.arguments, false)?;
                    Ok(format!("self::{name}(ctx, rt::call::on_class({args}))?"))
                }
                Target::Host(name) => {
                    self.host_edge(&name, c.range());
                    let args = self.args(&c.arguments, false)?;
                    Ok(format!("ctx.host.function(ctx, {name:?}, {args})?"))
                }
                Target::Unit(_) | Target::Constant(_) | Target::Class(_) => {
                    let f = self.expr(&c.func)?;
                    Ok(format!(
                        "rt::call::call(ctx, &{f}, {})?",
                        self.args(&c.arguments, false)?
                    ))
                }
            };
        }
        if let Expr::Attribute(a) = &*c.func {
            let name = &*self.stored(a.attr.as_str());
            let receiver = self.expr(&a.value)?;
            let boundary = &self.l.config.boundary;
            let answers = boundary.answers(name);
            // Of what may be of a class that the host answers a part of.
            let declared =
                answers || boundary.answers_member(name) && self.receiver_model(&a.value).is_none();
            // A record has none of the methods that a list or a pattern has.
            let known = match self.receiver_model(&a.value) {
                Some(_) => polyfill::recordset::NAMES.contains(&name),
                None => known_method(name),
            };
            let getter = format!("{name}{GETTER}");
            // A property may be a function. It is read before the arguments.
            let is_property = !a.value.is_literal_expr()
                && !a.value.is_f_string_expr()
                && self.l.slice.models_with(&getter).next().is_some()
                && self.reach(&a.value, &getter, c.range());
            let is_reached = self.reach(&a.value, name, c.range()) | is_property;
            if is_property && !answers {
                let args = self.args(&c.arguments, false)?;
                let (of, name) = (self.temp("o"), self.place(name));
                return Ok(format!(
                    "{{ let {of} = {receiver}; match rt::ops::property(ctx, &{of}, {name})? {{ \
                     Some(f) => rt::call::call(ctx, &f, {args})?, \
                     None => rt::ops::call_method(ctx, &{of}, {name}, {args})? }} }}"
                ));
            }
            if !is_reached && (answers || !known) {
                self.call_edge(
                    Edge::Host,
                    format!("{}::host::{name}", self.l.config.namespace),
                    c.range(),
                );
                if !declared {
                    let open = Residual {
                        reason: Reason::UnknownMethod,
                        what: name.to_owned(),
                        at: self.l.slice.modules[self.module].loc(c),
                    };
                    self.l.out.open.insert(open);
                }
            }
            if FEEDING_METHODS.contains(&name)
                && let [Expr::Generator(g)] = &*c.arguments.args
                && c.arguments.keywords.is_empty()
            {
                let (to, feed) = (self.temp("o"), self.temp("f"));
                let body = self.comprehension(&[&g.elt], &g.generators, |parts| {
                    format!("{feed}.push({})?;", parts[0])
                })?;
                let feeds = format!(
                    "let {feed} = rt::methods::Feed::new(&{to}, {})?; {body} {NONE}",
                    string(name)
                );
                // A method of a class may do with its items what it likes, so it is given
                // all of them, if they may be made before it starts.
                if !self.is_eager(&self.generator_path()) {
                    return Ok(format!("{{ let {to} = {receiver}; {feeds} }}"));
                }
                let args = self.args(&c.arguments, false)?;
                return Ok(format!(
                    "{{ let {to} = {receiver}; if rt::methods::Feed::is_for(&{to}) {{ {feeds} }} \
                     else {{ rt::ops::call_method(ctx, &{to}, {}, {args})? }} }}",
                    self.place(name)
                ));
            }
            let args = self.args(&c.arguments, CONSUMER_METHODS.contains(&name))?;
            if name == "_" {
                let module = self.term(&c.arguments);
                return Ok(format!(
                    "rt::translate::by(ctx, {module:?}, &{receiver}, {args})?"
                ));
            }
            return Ok(format!(
                "rt::ops::call_method(ctx, &{receiver}, {}, {args})?",
                self.place(name)
            ));
        }
        let f = self.expr(&c.func)?;
        Ok(format!(
            "rt::call::call(ctx, &{f}, {})?",
            self.args(&c.arguments, false)?
        ))
    }

    /// The model of a receiver, where the source states it.
    fn receiver_model(&self, e: &Expr) -> Option<String> {
        match e {
            Expr::Name(n) => {
                let own = self.receiver.as_deref() == Some(n.id.as_str())
                    && self
                        .frames
                        .iter()
                        .filter(|f| f.locals.contains_key(n.id.as_str()))
                        .count()
                        == 1;
                own.then(|| self.owner.as_ref().map(|(model, ..)| model.clone()))?
            }
            Expr::Subscript(s) => match (&*s.value, &*s.slice) {
                (Expr::Attribute(a), Expr::StringLiteral(model)) if a.attr.as_str() == "env" => {
                    Some(model.value.to_str().to_owned())
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Compile every method that `getattr(object, name)` may give: of an
    /// f-string those with its fixed parts in their name. Of any other name
    /// nothing is known, which the report says.
    fn reach_named(&mut self, object: &Expr, name: &Expr, call: &ExprCall) {
        let parts: Vec<Option<String>> = match name {
            Expr::StringLiteral(s) => vec![Some(s.value.to_str().to_owned())],
            Expr::FString(f) => {
                let mut parts = Vec::new();
                for part in &f.value {
                    match part {
                        FStringPartRef::Literal(text) => parts.push(Some(text.as_str().into())),
                        FStringPartRef::FString(f) => parts.extend(f.elements.iter().map(|part| {
                            let text = part.as_literal();
                            text.map(|text| text.value.to_string())
                        })),
                    }
                }
                parts
            }
            _ => vec![None],
        };
        // Fixed parts side by side are one.
        let mut parts = parts;
        parts.dedup_by(|part, before| match (before, part) {
            (Some(before), Some(part)) => {
                before.push_str(part);
                true
            }
            (None, None) => true,
            _ => false,
        });
        if parts.iter().all(Option::is_none) {
            let open = Residual {
                reason: Reason::UnknownMethod,
                what: "getattr()".to_owned(),
                at: self.l.slice.modules[self.module].loc(call),
            };
            self.l.out.open.insert(open);
            return;
        }
        let names: BTreeSet<&str> = self
            .l
            .slice
            .methods
            .keys()
            .map(|(_, method)| method.as_str())
            .filter(|method| fits(method.trim_end_matches(GETTER), &parts))
            .collect();
        for name in names {
            self.reach(object, name, call.range());
        }
        let classes = self.l.slice.classes.values();
        let members: BTreeSet<&String> = classes.flat_map(|class| class.members.keys()).collect();
        for name in members {
            if fits(name.trim_end_matches(SETTER), &parts) {
                self.l.name(name.trim_end_matches(SETTER));
            }
        }
    }

    /// Compile what `receiver.name` may reach in the slice, up to where the
    /// boundary cuts it. `false` when the slice has nothing of the kind.
    fn reach(&mut self, receiver: &Expr, name: &str, range: TextRange) -> bool {
        let slice = self.l.slice;
        // An object may be of any class that has it.
        let of_class =
            self.receiver_model(receiver).is_none() && self.l.name(name.trim_end_matches(GETTER));
        if of_class {
            let called = name.trim_end_matches(GETTER);
            let any = format!("{}::any::{called}", self.l.config.namespace);
            self.call_edge(Edge::MayDispatch, any, range);
        }
        // The records of a model may be of one that inherits from it.
        let known = self.receiver_model(receiver).map(|model| {
            let mut models = BTreeSet::new();
            for heir in slice.heirs(&model) {
                match slice.definer(&heir, name, None) {
                    Definer::Model(definer) => models.insert(definer),
                    Definer::Nobody => continue,
                    Definer::Unknown => return slice.models_with(name).map(Into::into).collect(),
                };
            }
            models
        });
        let mut models = match known {
            Some(models) => models,
            None => slice.models_with(name).map(Into::into).collect(),
        };
        // The boundary wins over a definition in the slice: it cuts there.
        let boundary = &self.l.config.boundary;
        let all = models.len();
        let mut cut = BTreeSet::new();
        models.retain(|model| {
            let crossed = boundary.crossed(model, name);
            let stays = crossed.is_none();
            cut.extend(crossed);
            stays
        });
        let called = name.trim_end_matches(GETTER);
        if all > 0 && boundary.answers(called) {
            cut.insert(called.to_owned());
        }
        for crossed in cut {
            let host = format!("{}::host::{crossed}", self.l.config.namespace);
            self.call_edge(Edge::Host, host, range);
        }
        if models.is_empty() {
            return all > 0 || of_class;
        }
        if let (Some(model), 1) = (models.first(), all) {
            if self.receiver_model(receiver).is_some() {
                let symbol = self.l.method(model, name);
                self.call_edge(Edge::Resolved, symbol, range);
                return true;
            }
        }
        let any = format!("{}::any::{name}", self.l.config.namespace);
        for model in &models {
            let symbol = self.l.method(model, name);
            self.l.out.implements.insert((symbol, any.clone()));
        }
        self.call_edge(Edge::MayDispatch, any, range);
        true
    }

    /// How an attribute that a class writes as `__name` is stored.
    fn stored(&self, name: &str) -> String {
        match &self.within {
            Some(class) => mangled(class, name),
            None => name.to_owned(),
        }
    }

    /// `super().name`, or a call of it, in a class that is no model.
    fn super_member(
        &mut self,
        at: &Expr,
        name: &str,
        inner: &ExprCall,
        arguments: Option<&Arguments>,
    ) -> R {
        let functions = self.frames.iter().filter(|f| f.function).count();
        let (Some(class), Some(first), 1, true) = (
            self.within.clone(),
            self.first.clone(),
            functions,
            inner.arguments.is_empty(),
        ) else {
            return self.fail(at, Reason::Super, format!("super().{name}"));
        };
        self.l.name(name);
        let any = format!("{}::any::{name}", self.l.config.namespace);
        self.call_edge(Edge::MayDispatch, any, at.range());
        let first = self.load(at, &first)?;
        Ok(match arguments {
            Some(arguments) => {
                let args = self.args(arguments, false)?;
                format!("rt::class::super_call(ctx, {class:?}, &{first}, {name:?}, {args})?")
            }
            None => format!("rt::class::super_attr(ctx, {class:?}, &{first}, {name:?})?"),
        })
    }

    /// Of `super()` and of `super(Class, object)` in a method of that class, the
    /// object if one is given. The search of another class begins elsewhere.
    fn super_object<'e>(&self, inner: &'e ExprCall) -> R<Option<&'e Expr>> {
        if inner.arguments.is_empty() {
            return Ok(None);
        }
        let own = self.owner.as_ref().and_then(|(model, name, nth)| {
            let defs = self.l.slice.methods.get(&(model.clone(), name.clone()))?;
            self.l.slice.class_name(*defs.get(*nth)?)
        });
        match &*inner.arguments.args {
            [Expr::Name(class), object]
                if Some(class.id.as_str()) == own
                    && self.mode(class.id.as_str()).is_none()
                    && inner.arguments.keywords.is_empty() =>
            {
                Ok(Some(object))
            }
            _ => self.fail(inner, Reason::Super, "super() of another class"),
        }
    }

    /// What `super()` calls the next definition on. An object that is given
    /// must be of a model that has this definition.
    fn super_receiver(&mut self, at: &Expr, object: Option<&Expr>, model: &str) -> R {
        let Some(object) = object else {
            let Some(first) = self.first.clone() else {
                return self.fail(at, Reason::Super, "super()");
            };
            return self.load(at, &first);
        };
        let object = self.expr(object)?;
        let heirs: Vec<String> = self.l.slice.heirs(model).into_iter().collect();
        Ok(format!("rt::call::of_model({object}, &{heirs:?})?"))
    }

    fn super_call(
        &mut self,
        at: &Expr,
        name: &str,
        inner: &ExprCall,
        arguments: Option<&Arguments>,
    ) -> R {
        let function_frames = self.frames.iter().filter(|f| f.function).count();
        let object = self.super_object(inner)?;
        let (Some((model, own, nth)), 1) = (self.owner.clone(), function_frames) else {
            return self.fail(at, Reason::Super, format!("super().{name}"));
        };
        let slice = self.l.slice;
        // Of another method, what the classes before this one define. It must not
        // be a property anywhere, which is read and not called.
        let nth = if own == name {
            nth
        } else {
            let getter = format!("{}{GETTER}", name.trim_end_matches(GETTER));
            if slice.models_with(&getter).next().is_some() {
                return self.fail(at, Reason::Super, format!("super().{name}"));
            }
            let at = |id: &MethodId| (id.module, id.class);
            let here = at(&self.l.definitions(&model, &own)[nth]);
            let theirs = self.l.definitions(&model, name);
            theirs.iter().filter(|id| at(id) < here).count()
        };
        // Before the earliest definition of a model come those that it inherits,
        // which must be the same for whatever inherits from the model.
        let own_model = model.clone();
        let this = self.super_receiver(at, object, &own_model)?;
        let args =
            arguments.map_or_else(|| Ok("rt::Args::new()".into()), |a| self.args(a, false))?;
        if nth > 0 {
            return self.super_to(at, name, &Definer::Model(model), nth, &this, &args);
        }
        // Before the earliest definition of a model come those that it inherits.
        let mut next: Vec<(Definer, Vec<String>)> = Vec::new();
        for heir in slice.heirs(&model) {
            let definer = slice.definer(&heir, name, Some(&model));
            match next.iter_mut().find(|(other, _)| *other == definer) {
                Some((_, heirs)) => heirs.push(heir),
                None => next.push((definer, vec![heir])),
            }
        }
        match &*next {
            [] => self.fail(at, Reason::Super, format!("super().{name}")),
            [(next, _)] => self.super_to(at, name, &next.clone(), 0, &this, &args),
            // What inherits from the model does not have the same below it, as
            // with a method of a mixin: the model of the records says which.
            _ => {
                let mut arms = Vec::new();
                for (definer, heirs) in next {
                    let call = self.super_to(at, name, &definer, 0, "this.clone()", &args)?;
                    let heirs: Vec<String> = heirs.iter().map(|heir| string(heir)).collect();
                    arms.push(format!("{} => {call},\n", heirs.join(" | ")));
                }
                let arms = arms.concat();
                // An error fits whatever the function around it returns, also the
                // body of a `try`.
                let what = string(&format!("super().{name} of {own_model}"));
                Ok(format!(
                    "{{\nlet this = {this};\nmatch &*rt::call::model_of(&this)? {{\n{arms}_ => return Err(rt::Exc::not_lowered({what})),\n}}\n}}"
                ))
            }
        }
    }

    /// The call of what is below a method for the models that have `next` there:
    /// a method of the slice, or what the host answers.
    fn super_to(
        &mut self,
        at: &Expr,
        name: &str,
        next: &Definer,
        nth: usize,
        this: &str,
        args: &str,
    ) -> R {
        let boundary = &self.l.config.boundary;
        // The host is asked for a property by its name.
        let plain = name.trim_end_matches(GETTER);
        let next = match next {
            Definer::Model(next) if nth == 0 && boundary.cuts_only(next, plain) => {
                Err(format!("{next}.{plain}"))
            }
            Definer::Model(next) => Ok(next.clone()),
            Definer::Nobody if boundary.answers(plain) => Err(plain.to_owned()),
            Definer::Nobody | Definer::Unknown => {
                return self.fail(at, Reason::Super, format!("super().{name}"));
            }
        };
        let next = match next {
            Ok(next) => next,
            Err(crossed) => {
                let symbol = format!("{}::host::{crossed}", self.l.config.namespace);
                self.call_edge(Edge::Host, symbol, at.range());
                return Ok(format!(
                    "rt::ops::call_super(ctx, &{this}, {}, {args})?",
                    string(plain)
                ));
            }
        };
        let nth = if nth > 0 {
            nth - 1
        } else {
            self.l.definitions(&next, name).len() - 1
        };
        let unit = Unit::Method {
            model: next,
            name: name.to_owned(),
            nth,
        };
        let (ident, symbol) = (self.l.rust_ident(&unit), self.l.symbol(&unit));
        self.call_edge(Edge::Resolved, symbol, at.range());
        self.l.enqueue(unit);
        let args = args.replacen(
            "rt::Args::new()",
            &format!("rt::Args::new().pos({this})"),
            1,
        );
        Ok(format!("self::{ident}(ctx, {args})?"))
    }
}

/// The Codegraph symbol of a unit. A definition that another overrides carries
/// its module, and its position where one module has several, so that they stay
/// apart.
pub(crate) fn symbol(slice: &Slice, ns: &str, unit: &Unit) -> String {
    match unit {
        Unit::Method { model, name, nth } => {
            let defs = &slice.methods[&(model.clone(), name.clone())];
            if *nth + 1 == defs.len() {
                return format!("{ns}::{model}::{name}");
            }
            let at = defs[*nth].module;
            let module = &slice.modules[at].name;
            let shared = defs[..defs.len() - 1]
                .iter()
                .filter(|d| d.module == at)
                .count()
                > 1;
            if shared {
                format!("{ns}::{module}::{model}::{name}::{nth}")
            } else {
                format!("{ns}::{module}::{model}::{name}")
            }
        }
        Unit::Function { module, name } | Unit::Constant { module, name } => {
            format!("{ns}::{}::{name}", slice.modules[*module].name)
        }
        Unit::Member { class, name } => format!("{ns}::{class}::{name}"),
        Unit::Import { module } => format!("{ns}::{}::<module>", slice.modules[*module].name),
    }
}

/// Declare a local that has no value yet.
fn declare(code: &mut String, name: &str, scope: &Scope) -> Mode {
    if scope.captured.contains(name) {
        let _ = writeln!(code, "let l_{name} = rt::unbound();");
        Mode::Cell
    } else {
        let _ = writeln!(code, "let mut l_{name} = rt::Value::Unbound;");
        Mode::Plain
    }
}

/// Whether a function rebinds its first parameter, after which it no longer
/// has to be a record of the method's model.
fn rebinds_first(parameters: &Parameters, body: &[Stmt]) -> bool {
    let Some(first) = parameters.iter_non_variadic_params().next() else {
        return true;
    };
    Scope::function(&Parameters::default(), body)
        .bound
        .contains(first.name().as_str())
}

/// Whether a function does nothing with its first parameter but call methods
/// that are of the class: it then cannot tell a class from its records.
fn only_calls_methods_of_first(parameters: &Parameters, body: &[Stmt], slice: &Slice) -> bool {
    struct Uses<'a>(&'a str, bool, &'a Slice);
    impl<'a> Visitor<'a> for Uses<'a> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            let is_first = |e: &Expr| matches!(e, Expr::Name(name) if name.id == self.0);
            if let Expr::Call(call) = expr
                && let Expr::Attribute(method) = &*call.func
                && is_first(&method.value)
                && self.2.is_of_the_class(method.attr.as_str())
            {
                self.visit_arguments(&call.arguments);
                return;
            }
            self.1 |= is_first(expr);
            visitor::walk_expr(self, expr);
        }
    }
    let Some(first) = parameters.iter_non_variadic_params().next() else {
        return false;
    };
    let mut uses = Uses(first.name().as_str(), false, slice);
    uses.visit_body(body);
    !uses.1
}

fn known_method(name: &str) -> bool {
    polyfill::methods::NAMES.contains(&name) || polyfill::recordset::NAMES.contains(&name)
        // `env._()`, the translation function of an environment.
        || name == "_"
}

/// Run a part of a context manager that has a `yield`, up to the code for the
/// case that it ended before one, as `done`. That code must close two blocks.
fn entered(at: &str, inner: &str) -> String {
    format!(
        "let {at}: rt::R<rt::context::Entry> = (|| {{\n{inner}}})();\nlet {at} = match {at} {{\nOk(rt::context::Entry::At(at)) => at,\ndone => {{\nlet done = done.map(rt::context::Entry::left);\n"
    )
}

/// How a generator function gives its items.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Yields {
    /// All of them are made when it is called, which has to be declared.
    AtOnce,
    /// Each when it is asked for.
    Lazily,
}

/// The first statement with a `yield` in it that something surrounds which is
/// to be done afterwards, however that ends.
fn yields_within(stmt: &Stmt) -> Option<&Stmt> {
    let surrounds = match stmt {
        Stmt::With(_) => true,
        Stmt::Try(t) => !t.finalbody.is_empty(),
        _ => false,
    };
    if surrounds {
        return yields(stmt).then_some(stmt);
    }
    match stmt {
        Stmt::If(s) => {
            let others = s.elif_else_clauses.iter().flat_map(|c| &c.body);
            s.body.iter().chain(others).find_map(yields_within)
        }
        Stmt::For(s) => s.body.iter().chain(&s.orelse).find_map(yields_within),
        Stmt::While(s) => s.body.iter().chain(&s.orelse).find_map(yields_within),
        Stmt::Match(s) => s.cases.iter().flat_map(|c| &c.body).find_map(yields_within),
        Stmt::Try(t) => {
            let handled = t.handlers.iter().flat_map(|h| {
                let ruff_python_ast::ExceptHandler::ExceptHandler(h) = h;
                &h.body
            });
            let all = t.body.iter().chain(handled).chain(&t.orelse);
            all.into_iter().find_map(yields_within)
        }
        _ => None,
    }
}

/// Whether a statement of this function yields.
fn yields(stmt: &Stmt) -> bool {
    Scope::function(&Parameters::default(), std::slice::from_ref(stmt)).yields
}

fn stmt_kind(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::With(_) => "async with",
        Stmt::ClassDef(_) => "a nested class",
        Stmt::Import(_) | Stmt::ImportFrom(_) => "an import in a function",
        Stmt::Global(_) => "global",
        _ => "this statement",
    }
}

fn expr_kind(expr: &Expr) -> &'static str {
    match expr {
        Expr::Yield(_) | Expr::YieldFrom(_) => "yield as an expression",
        Expr::Await(_) => "await",
        Expr::TString(_) => "a template string",
        Expr::Starred(_) => "a starred expression",
        Expr::EllipsisLiteral(_) => "...",
        _ => "this expression",
    }
}

/// Whether a name consists of fixed parts with anything in place of each
/// `None`. Between two fixed parts there is one.
fn fits(name: &str, parts: &[Option<String>]) -> bool {
    let (mut rest, mut anywhere) = (name, false);
    let last = parts.iter().rposition(Option::is_some);
    for (at, part) in parts.iter().enumerate() {
        let Some(part) = part.as_deref() else {
            anywhere = true;
            continue;
        };
        rest = match (anywhere, Some(at) == last && at + 1 == parts.len()) {
            (false, _) => match rest.strip_prefix(part) {
                Some(rest) => rest,
                None => return false,
            },
            // Nothing comes after it.
            (true, true) => return rest.ends_with(part),
            // The first place leaves the most for what comes after.
            (true, false) => match rest.find(part) {
                Some(at) => &rest[at + part.len()..],
                None => return false,
            },
        };
        anywhere = false;
    }
    anywhere || rest.is_empty()
}

/// Whether CPython's compiler makes one constant of an expression: a literal,
/// a number with a sign, and a tuple of such.
fn folds_to_a_constant(e: &Expr) -> bool {
    match e {
        Expr::NumberLiteral(_)
        | Expr::StringLiteral(_)
        | Expr::BytesLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::NoneLiteral(_)
        | Expr::EllipsisLiteral(_) => true,
        Expr::UnaryOp(u) => {
            matches!(
                u.op,
                ruff_python_ast::UnaryOp::USub | ruff_python_ast::UnaryOp::UAdd
            ) && u.operand.is_number_literal_expr()
        }
        Expr::Tuple(t) => t.elts.iter().all(folds_to_a_constant),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::fits;

    #[test]
    fn a_name_fits_its_fixed_parts() {
        let parts = |pattern: &str| -> Vec<Option<String>> {
            let fixed = pattern
                .split('*')
                .map(|part| (!part.is_empty()).then(|| part.to_owned()));
            let mut parts = Vec::new();
            for (at, part) in fixed.enumerate() {
                if at > 0 {
                    parts.push(None);
                }
                parts.extend(part.map(Some));
            }
            parts
        };
        for (pattern, name, expected) in [
            ("as_*_text", "as_long_text", true),
            ("as_*_text", "as__text", true),
            ("as_*_text", "as_text", false),
            ("as_*_text", "as_a_text_text", true),
            ("as_*", "as_", true),
            ("*_a_*_a", "x_a_a", false),
            ("*_a_*_a", "x_a_a_a", true),
            ("*ab*b", "abb", true),
            ("same", "same", true),
            ("same", "same_not", false),
            (
                "**************_missing",
                "a_name_of_many_letters_more",
                false,
            ),
        ] {
            assert_eq!(fits(name, &parts(pattern)), expected, "{pattern} {name}");
        }
    }
}
