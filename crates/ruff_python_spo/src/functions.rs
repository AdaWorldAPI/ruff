//! Method analysis: decorators → `@api.depends` args; body → reads / raises /
//! traverses / `writes` / `guarded_writes` / `calls` (the DTO-arm quartet,
//! see `.claude/knowledge/fuzzy-recipe-codebook.md` §2).
//!
//! The body walk uses ruff's own [`Visitor`] (the existing mechanism) rather
//! than hand-rolling recursion. `Visitor` walks in evaluation order, so a
//! `for line in self.line_ids:` loop binds `line` (carrying its `line_ids`
//! relation prefix) *before* its body is visited — that's what lets
//! `line.amount` register as a read of `line_ids.amount`, preserving the
//! relation hop instead of collapsing it to a bare `amount`.
//!
//! # Which names denote a recordset
//!
//! `self` starts bound with the empty prefix. A loop variable, an assigned
//! local or an annotated local is bound to whatever recordset its value
//! denotes (`BodyWalker::binding_of`): a bound name, a relation of one
//! (`self.line_ids`), a same-model ORM call on one (`self.filtered(...)`,
//! `self.with_context(...)`), an element or slice of one, or a set operation
//! (`-`, `|`, `&`) whose operands share one binding or, in an Odoo model,
//! whose left operand is the own recordset (Odoo rejects mixed models, so the
//! result is of the left operand's model). Any other value
//! (`other_records`, `self.mapped(...)`, `self.env['res.partner']`) drops the
//! name's binding, so a name never keeps a binding it no longer has:
//!
//! ```python
//! for record in self: ...
//! for record in other_records:
//!     record.state = 'done'    # not a write: `record` is no longer `self`
//! ```
//!
//! An unpacked target (`for record, value in pairs:`) and a `with ... as`
//! target lose their binding. The walk follows source order, not control
//! flow: a rebind inside one branch of an `if` holds for the code after it.
//!
//! # The DTO-arm quartet (populated here; mirrors `ruff_ruby_spo`)
//!
//! - **`writes`** (Authoritative) — `self.<f> = …` / `<record-var>.<f> = …`
//!   store targets, the field rendered through the SAME relation-prefix
//!   machinery `reads` uses (`move.amount_total` inside `for move in self:`
//!   writes `amount_total`, not `move.amount_total` — `move` IS `self`, prefix
//!   `""`). A plain local assignment (`total = 0`, target is a bare `Name`
//!   with no record-var binding) is deliberately NOT a write.
//! - **`guarded_writes`** (Authoritative, always ⊆ `writes`) — the J1 fact.
//!   Three Python spellings are covered (mirrors ruby's blank-guard +
//!   `OrAsgn` arms):
//!   1. `if not self.x: self.x = v` — `Expr::UnaryOp(Not)` guard, the write
//!      is a DIRECT statement in the `if`-body (no dominator analysis — a
//!      write nested under a further conditional is NOT claimed, same as
//!      ruby's `claim_if_writes`).
//!   2. `if self.x is None: self.x = v` — `Expr::Compare([Is], [None])` guard.
//!   3. `self.x = self.x or v` — an `Expr::BoolOp(Or)` RHS whose first
//!      operand reads the SAME field the assignment writes (the Python
//!      spelling of ruby's `self.x ||= v` `OrAsgn` idiom).
//!
//!   NOT covered (honest gaps, not silently dropped): `unless`-style
//!   `if self.x: pass else: self.x = v`, `elif` chains, `x == False` guards,
//!   `getattr`/`setattr` forms.
//!   In an Odoo model ([`Frontend::Odoo`]), a `write`/`update` call on a
//!   tracked recordset whose first argument is a dict literal also writes
//!   each string-literal key
//!   (`self.write({'state': 'posted'})` writes `state`); see
//!   `BodyWalker::record_dict_writes`.
//! - **`calls`** (Inferred) — a dispatch of one of the closed
//!   [`ORM_MUTATORS`] verbs, recorded as `"<receiver>.<method>"`. The
//!   receiver is rendered by [`BodyWalker::receiver_label`]: a bound
//!   record-var (including bare `self`) renders as its relation path: e.g.
//!   `self.line_ids.unlink()` → `"line_ids.unlink"`.
//! - **`self_calls`** — the methods the body calls on its own recordset, as
//!   written: `self.<m>(…)`, and `<v>.<m>(…)` where `<v>` is bound to the own
//!   recordset with the empty prefix (`for move in self: move._post()`,
//!   `todo = self.filtered(…); todo._post()`). An
//!   [`ORM_MUTATORS`] verb is a `calls` entry instead. The name is recorded
//!   whether or not the class body defines it (`self.filtered(…)` records
//!   `filtered`); resolving it against the class is the consumer's job, as
//!   for the Ruby frontend's `Function::self_calls`. A call inside a `with`
//!   item counts (`with self._check_balanced(c):` records `_check_balanced`).
//!   The callee attribute is still visited as a load, so it also stays in
//!   `reads` as before. Calls on another receiver expression
//!   (`self.filtered(…)._post()`, `super()._post()`) are not recorded.
//! - **`super_calls`** — the reaches into an inherited implementation, in
//!   source order, deduplicated, each with its [`SuperCallKind`]. A member
//!   reached through `super(…)` counts whether it is called or only read:
//!   `super()._sequence_regex` continues a `@property` along the same method
//!   resolution order as `super().write(vals)` continues a method.
//!   - `super().write(vals)` inside `def write` is
//!     [`SuperCallKind::Cooperative`]; `super()._other()` inside
//!     `def write` is [`SuperCallKind::OtherMethod`];
//!   - `super(AccountMove, self).write(vals)` is
//!     [`SuperCallKind::Explicit`], with the class as written;
//!   - `models.Model.write(self, vals)` inside `def write` is
//!     [`SuperCallKind::ParentInvocation`]. A call through a class of a
//!     *different* method (`fields.Datetime.context_timestamp(self, t)`) is
//!     not recorded: it reads the same as a utility function that takes the
//!     record;
//!   - any other `super(…)` — stored (`parent = super()`), passed to
//!     `getattr`, or written inside the body of a nested function, class or
//!     lambda, where a zero-argument `super()` does not denote the method's
//!     own class — is [`SuperCallKind::Dynamic`], keeping any class it
//!     names. A nested definition's decorators, defaults, annotations and
//!     bases run in the method itself and are read as the method's own.
//!
//!   Nothing is resolved here: which declaration a continuation reaches
//!   depends on the method resolution order of the class's inheritance
//!   closure, which the consumer knows and this frontend does not.
//! - **helpers** — N/A for this frontend. Odoo/Python has no method
//!   visibility keyword the way Ruby has `private`/`protected`; every
//!   `Stmt::FunctionDef` in a model class body already lands in
//!   `RawClass::methods` → `Model::functions` unconditionally
//!   (`walk.rs::walk_class`, the `Stmt::FunctionDef(func) => …` arm has no
//!   filter). There is no non-routable subset to split off, so there is no
//!   `helpers` vec to thread through here — see
//!   `.claude/knowledge/fuzzy-recipe-codebook.md` §2's coverage table.

use std::collections::{HashMap, HashSet};

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, BoolOp, CmpOp, Expr, Stmt, StmtFunctionDef, UnaryOp};

use ruff_spo_triplet::{SuperCall, SuperCallKind};

use crate::{RawMethod, expr_str};

/// The closed set of Odoo ORM lifecycle mutators. A dispatch of one of these
/// marks a method as a *command* (mutates persistent state) rather than a
/// *query* — the command-shape counterpart of `reads`/`traverses`. Mirrors
/// ruby's `AR_MUTATORS`: deliberately narrow (not every call, just the ORM's
/// own mutator vocabulary) per `.claude/knowledge/fuzzy-recipe-codebook.md`
/// §2.
const ORM_MUTATORS: &[&str] = &[
    "create",
    "write",
    "unlink",
    "update",
    "copy",
    "flush_recordset",
];

/// Odoo `BaseModel` methods whose result is a recordset of the same model as
/// the receiver: `self.filtered(...)` is a subset of `self`, `self.sudo()`
/// the same records in another environment, `self.browse(ids)` and
/// `self.search(domain)` records of the receiver's model, `self.create(...)`
/// and `self.copy()` new records of it. A local assigned from one of these
/// keeps the receiver's binding (see [`BodyWalker::binding_of`]); any other
/// call (`self.mapped("line_ids")`, `self._get_lines()`) may return another
/// model, so it drops the binding. Deliberately closed, like
/// [`ORM_MUTATORS`].
const SAME_MODEL_METHODS: &[&str] = &[
    "filtered",
    "filtered_domain",
    "sorted",
    "with_context",
    "with_company",
    "with_user",
    "with_env",
    "with_prefetch",
    "sudo",
    "exists",
    "browse",
    "search",
    "create",
    "copy",
];

/// Which frontend a method body belongs to. The walk is the same for both;
/// only the Odoo arm reads a dict literal passed to `write`/`update` as field
/// writes, because on a plain class `self.data.update({...})` updates a dict.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Frontend {
    /// An Odoo model method: `write`/`update` take a field-value dict.
    Odoo,
    /// A method of a plain Python class.
    Plain,
}

/// Analyse a method into its decorator + body facts.
pub(crate) fn analyze_method(func: &StmtFunctionDef, frontend: Frontend) -> RawMethod {
    let mut depends = Vec::new();
    let mut constrains = Vec::new();
    let mut onchange = Vec::new();
    for decorator in &func.decorator_list {
        if let Expr::Call(call) = &decorator.expression {
            let args = || call.arguments.args.iter().filter_map(expr_str);
            match terminal_name(&call.func) {
                Some("depends") => depends.extend(args()),
                Some("constrains") => constrains.extend(args()),
                Some("onchange") => onchange.extend(args()),
                _ => {}
            }
        }
    }

    let mut walker = BodyWalker::new(func.name.id.as_str(), frontend);
    walker.visit_body(&func.body);

    RawMethod {
        name: func.name.id.as_str().to_string(),
        depends,
        constrains,
        onchange,
        reads: dedup(walker.reads),
        raises: dedup(walker.raises),
        traverses: dedup(walker.traverses),
        writes: dedup(walker.writes),
        guarded_writes: dedup(walker.guarded_writes),
        calls: dedup(walker.calls),
        self_calls: dedup(walker.self_calls),
        super_calls: dedup(walker.super_calls),
    }
}

/// Walks a method body collecting record-variable field reads, raised
/// exception types, and relation traversals.
struct BodyWalker {
    /// Variables bound to a recordset, mapped to the **relation prefix** that
    /// reaches them: `self` → `""` (direct), and a loop variable from
    /// `for line in self.line_ids:` → `"line_ids"`, so `line.amount` reads
    /// `line_ids.amount`. Nested loops compose the prefix.
    record_vars: HashMap<String, String>,
    reads: Vec<String>,
    raises: Vec<String>,
    traverses: Vec<String>,
    /// Own-field store targets (`self.<f> = …` / `<record-var>.<f> = …`).
    /// Authoritative; command-shape counterpart of `reads`.
    writes: Vec<String>,
    /// The J1 subset of `writes` guarded by a blank/`None` test (or an
    /// `x or default` RHS) on the same field. Always ⊆ `writes`.
    guarded_writes: Vec<String>,
    /// Closed-set ORM-mutator dispatches, as `"<receiver>.<method>"`.
    calls: Vec<String>,
    /// Methods called on the method's own recordset (see the module doc).
    self_calls: Vec<String>,
    /// The name of the method whose body this is: a zero-argument
    /// `super().<m>()` continues this method when `<m>` equals it.
    method: String,
    /// How many nested function or lambda scopes enclose the expression
    /// being visited. Inside one, a zero-argument `super()` refers to the
    /// nested scope's first argument, not to the method's class.
    nested: u32,
    /// Calls into an inherited implementation (see the module doc).
    super_calls: Vec<SuperCall>,
    /// The frontend the body belongs to (see [`Frontend`]).
    frontend: Frontend,
    /// The `super(…)` call nodes already recorded as the receiver of a
    /// continuation, by address, so that the visit of the inner node does not
    /// record it a second time as a dynamic `super()`.
    named_supers: HashSet<usize>,
}

impl BodyWalker {
    fn new(method: &str, frontend: Frontend) -> Self {
        Self {
            record_vars: HashMap::from([("self".to_string(), String::new())]),
            reads: Vec::new(),
            raises: Vec::new(),
            traverses: Vec::new(),
            writes: Vec::new(),
            guarded_writes: Vec::new(),
            calls: Vec::new(),
            self_calls: Vec::new(),
            method: method.to_string(),
            nested: 0,
            super_calls: Vec::new(),
            named_supers: HashSet::new(),
            frontend,
        }
    }

    /// Walk the body of a function or class defined inside the method. The
    /// body is a scope of its own: a zero-argument `super()` there does not
    /// denote the method's class, and a name it binds (`self = None`) does
    /// not change what the name denotes in the method after the definition.
    fn visit_nested_body<'a>(&mut self, body: &'a [Stmt])
    where
        Self: Visitor<'a>,
    {
        let outer_bindings = self.record_vars.clone();
        self.nested += 1;
        self.visit_body(body);
        self.nested -= 1;
        self.record_vars = outer_bindings;
    }

    /// Record `expr` if it reaches into an inherited implementation (see
    /// the module doc for the kinds).
    fn record_super_call(&mut self, expr: &Expr) {
        match expr {
            // `super(…).m`, called or not: `super().write(vals)`, and a
            // property read through the parent, `super()._sequence_regex`.
            // Both look `m` up along the same method resolution order.
            Expr::Attribute(attr)
                if let Expr::Call(inner) = &*attr.value
                    && is_super(inner) =>
            {
                self.named_supers.insert(node_address(inner));
                let method = attr.attr.id.to_string();
                let zero_args =
                    inner.arguments.args.is_empty() && inner.arguments.keywords.is_empty();
                let kind = if self.nested > 0 {
                    SuperCallKind::Dynamic
                } else if zero_args && method == self.method {
                    SuperCallKind::Cooperative
                } else if zero_args {
                    SuperCallKind::OtherMethod
                } else {
                    SuperCallKind::Explicit
                };
                self.super_calls.push(SuperCall {
                    method,
                    kind,
                    class: written_class(inner),
                });
            }
            // `C.m(self, …)` inside `def m`.
            Expr::Call(call)
                if self.nested == 0
                    && let Expr::Attribute(attr) = &*call.func
                    && attr.attr.id.as_str() == self.method
                    && let Some(class) = dotted_name(&attr.value)
                    && !self.names_a_recordset(&attr.value)
                    && call
                        .arguments
                        .args
                        .first()
                        .is_some_and(|a| self.binding_of(a).as_deref() == Some("")) =>
            {
                self.super_calls.push(SuperCall {
                    method: attr.attr.id.to_string(),
                    kind: SuperCallKind::ParentInvocation,
                    class,
                });
            }
            // Any other `super(…)`: its continuation is not named here.
            Expr::Call(call)
                if is_super(call) && !self.named_supers.contains(&node_address(call)) =>
            {
                self.super_calls.push(SuperCall {
                    method: String::new(),
                    kind: SuperCallKind::Dynamic,
                    class: written_class(call),
                });
            }
            _ => {}
        }
    }

    /// Whether the base name of `expr` is a bound record variable
    /// (`self.line_ids` in `self.line_ids.write(self)` is not a class).
    fn names_a_recordset(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Name(name) => self.record_vars.contains_key(name.id.as_str()),
            Expr::Attribute(attr) => self.names_a_recordset(&attr.value),
            _ => false,
        }
    }

    /// If `expr` is `<record-var>.<attr>`, the relation path it denotes
    /// (`self.line_ids` → `"line_ids"`; `line.tax_ids` with `line`→`line_ids`
    /// → `"line_ids.tax_ids"`). `None` if the base isn't a known record var.
    fn relation_path(&self, expr: &Expr) -> Option<String> {
        if let Expr::Attribute(attr) = expr
            && let Expr::Name(base) = &*attr.value
            && let Some(prefix) = self.record_vars.get(base.id.as_str())
        {
            return Some(join_path(prefix, attr.attr.id.as_str()));
        }
        None
    }

    /// The relation prefix of the recordset `value` denotes, if it is one this
    /// walker tracks:
    ///
    /// - a bound record variable: `moves = self`;
    /// - a relation of one: `lines = self.line_ids`;
    /// - a [`SAME_MODEL_METHODS`] call on one: `todo = self.filtered(...)`,
    ///   `self = self.with_context(...)`;
    /// - an element or slice of one: `first = self[0]` (a string key, as in
    ///   `self.env['res.partner']`, is a registry lookup and is not);
    /// - a set operation between two recordsets of one binding, or, in an
    ///   Odoo model, whose left operand is the own recordset
    ///   (`to_post = self - future_moves`, `to_post |= partial.exchange_move_id`);
    ///   see [`Self::keeps_left_binding`].
    ///
    /// `None` for anything else.
    fn binding_of(&self, value: &Expr) -> Option<String> {
        match value {
            Expr::Name(name) => self.record_vars.get(name.id.as_str()).cloned(),
            Expr::Attribute(_) => self.relation_path(value),
            Expr::Call(call)
                if let Expr::Attribute(attr) = &*call.func
                    && SAME_MODEL_METHODS.contains(&attr.attr.id.as_str()) =>
            {
                self.binding_of(&attr.value)
            }
            // `self.env['account.move.line']` is a registry lookup that
            // returns another model; a recordset is indexed by integer or
            // slice (`self[0]`, `self[:10]`), never by a string.
            Expr::Subscript(sub) if !sub.slice.is_string_literal_expr() => {
                self.binding_of(&sub.value)
            }
            Expr::BinOp(bin)
                if matches!(
                    bin.op,
                    ast::Operator::Sub | ast::Operator::BitOr | ast::Operator::BitAnd
                ) =>
            {
                let left = self.binding_of(&bin.left)?;
                (self.keeps_left_binding(&left)
                    || self.binding_of(&bin.right).as_ref() == Some(&left))
                .then_some(left)
            }
            _ => None,
        }
    }

    /// Whether a set operation (`-`, `|`, `&`) whose left operand has the
    /// binding `left` keeps it whatever the right operand is.
    ///
    /// True only in an Odoo model and only when the left operand is the
    /// method's own recordset (the empty prefix: `self`, or a same-model
    /// subset of it). Odoo's `BaseModel.__sub__`, `__and__` and `union` raise
    /// `TypeError` on mixed models and return `self.browse(...)`, so the
    /// result is a recordset of the left operand's model. A relation prefix
    /// may name a scalar or Json field (`self.data | {'extra': 1}` is a dict
    /// union), and a plain class's `__or__` may return anything; there both
    /// operands must share the binding.
    fn keeps_left_binding(&self, left: &str) -> bool {
        self.frontend == Frontend::Odoo && left.is_empty()
    }

    /// Rebind the names in an assignment or loop target. A single name takes
    /// `prefix` (a tracked recordset) or loses its binding (`None`): after
    /// `for record in other_records:` or `move = other_record`, the name no
    /// longer denotes the recordset it was bound to before. Names inside a
    /// tuple or starred target (`move, line = pair`) always lose their
    /// binding, since the walker does not track what an unpacked element is.
    fn rebind(&mut self, target: &Expr, prefix: Option<String>) {
        match target {
            Expr::Name(name) => match prefix {
                Some(prefix) => {
                    self.record_vars.insert(name.id.to_string(), prefix);
                }
                None => {
                    self.record_vars.remove(name.id.as_str());
                }
            },
            Expr::Tuple(tuple) => {
                for elt in &tuple.elts {
                    self.rebind(elt, None);
                }
            }
            Expr::List(list) => {
                for elt in &list.elts {
                    self.rebind(elt, None);
                }
            }
            Expr::Starred(starred) => self.rebind(&starred.value, None),
            _ => {}
        }
    }

    /// Best-effort label for a call receiver, mirroring ruby's
    /// `receiver_label`: a bound record-var (including bare `self`) renders
    /// as its relation path (`""` prefix → `"self"`); an unresolved local
    /// renders as its own identifier; anything else is `"<expr>"`.
    fn receiver_label(&self, expr: &Expr) -> String {
        if let Expr::Name(name) = expr
            && let Some(prefix) = self.record_vars.get(name.id.as_str())
        {
            return if prefix.is_empty() {
                "self".to_string()
            } else {
                prefix.clone()
            };
        }
        if let Some(path) = self.relation_path(expr) {
            return path;
        }
        if let Expr::Name(name) = expr {
            return name.id.to_string();
        }
        "<expr>".to_string()
    }

    /// `<recordset>.write({'f': v, ...})` / `.update({...})`: each string-literal
    /// key of a dict-literal first argument is a write of that field on the
    /// receiver's recordset, rendered through its relation prefix like a store
    /// target (`self.line_ids.write({'name': n})` writes `line_ids.name`).
    /// Nothing is recorded when the receiver is not a tracked recordset, the
    /// argument is not a dict literal (`self.write(vals)`), a key is not a
    /// string literal (`{**vals}`, `{key: v}`), or `update` is called on an
    /// attribute (`self.data.update({...})` may update a Json field's dict).
    fn record_dict_writes(&mut self, call: &ast::ExprCall, attr: &ast::ExprAttribute) {
        if self.frontend != Frontend::Odoo || !matches!(attr.attr.id.as_str(), "write" | "update") {
            return;
        }
        // `update` is also a dict method: on an attribute (`self.data`, a Json
        // field) it updates a dict, and the walker does not know field types.
        // Only a bound name or a same-model call counts as its recordset;
        // `write` has no dict reading, so a relation attribute counts for it.
        if attr.attr.id.as_str() == "update" && matches!(&*attr.value, Expr::Attribute(_)) {
            return;
        }
        let Some(prefix) = self.binding_of(&attr.value) else {
            return;
        };
        let Some(Expr::Dict(dict)) = call.arguments.args.first() else {
            return;
        };
        for item in &dict.items {
            if let Some(Expr::StringLiteral(key)) = &item.key {
                self.writes.push(join_path(&prefix, key.value.to_str()));
            }
        }
    }

    /// `self.x = self.x or v` (or a bound record-var's field) — the Python
    /// spelling of ruby's `self.x ||= v` `OrAsgn` default idiom: an
    /// `Expr::BoolOp(Or)` RHS whose first operand reads the same field the
    /// assignment writes.
    fn is_or_guarded_default(&self, field: &str, value: &Expr) -> bool {
        if let Expr::BoolOp(b) = value
            && b.op == BoolOp::Or
            && let Some(first) = b.values.first()
        {
            return self.relation_path(first).as_deref() == Some(field);
        }
        false
    }

    /// `not self.x` / `self.x is None` (or a bound record-var's field) → the
    /// guarded field path. Mirrors ruby's `blank_guarded_field` /
    /// `present_guarded_field`; see the module doc for the spellings NOT
    /// covered.
    fn blank_guarded_field(&self, test: &Expr) -> Option<String> {
        match test {
            Expr::UnaryOp(u) if u.op == UnaryOp::Not => self.relation_path(&u.operand),
            Expr::Compare(c) => match c.as_single() {
                Some((left, CmpOp::Is, Expr::NoneLiteral(_))) => self.relation_path(left),
                _ => None,
            },
            _ => None,
        }
    }

    /// If any TOP-LEVEL statement in `body` directly assigns `field` (no
    /// recursion into nested compound statements — mirrors ruby's
    /// local-only `claim_if_writes`), record it as a guarded (default)
    /// write. The write itself is captured separately by the generic
    /// `Stmt::Assign` handling in [`Visitor::visit_stmt`] when the nested
    /// statement is walked.
    fn claim_guarded_write(&mut self, body: &[Stmt], field: &str) {
        let guarded = body.iter().any(|stmt| {
            if let Stmt::Assign(assign) = stmt {
                assign
                    .targets
                    .iter()
                    .any(|t| self.relation_path(t).as_deref() == Some(field))
            } else {
                false
            }
        });
        if guarded {
            self.guarded_writes.push(field.to_string());
        }
    }
}

/// The class written as the first argument of a `super(…)` call, dotted as
/// written (`AccountMove` in `super(AccountMove, self)`); empty for a
/// zero-argument `super()`. Independent of the continuation's kind: a
/// [`SuperCallKind::Dynamic`] `parent = super(AccountMove, self)` still
/// names its class.
fn written_class(call: &ast::ExprCall) -> String {
    call.arguments
        .args
        .first()
        .and_then(dotted_name)
        .unwrap_or_default()
}

impl<'a> Visitor<'a> for BodyWalker {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        // A nested function or class body is a scope of its own for
        // `super()` (see the module doc); its other facts are collected as
        // before. Only the body is: decorators, parameter defaults and
        // annotations, and class bases are evaluated in the enclosing method
        // when the definition runs, so `def helper(v=super().write(vals))`
        // is the method's own continuation.
        match stmt {
            Stmt::FunctionDef(def) => {
                for decorator in &def.decorator_list {
                    self.visit_decorator(decorator);
                }
                if let Some(type_params) = &def.type_params {
                    self.visit_type_params(type_params);
                }
                self.visit_parameters(&def.parameters);
                if let Some(returns) = &def.returns {
                    self.visit_annotation(returns);
                }
                self.visit_nested_body(&def.body);
                return;
            }
            Stmt::ClassDef(class) => {
                for decorator in &class.decorator_list {
                    self.visit_decorator(decorator);
                }
                if let Some(type_params) = &class.type_params {
                    self.visit_type_params(type_params);
                }
                if let Some(arguments) = &class.arguments {
                    self.visit_arguments(arguments);
                }
                self.visit_nested_body(&class.body);
                return;
            }
            _ => {}
        }
        if let Stmt::For(for_stmt) = stmt {
            // The relation prefix the loop variable inherits.
            let bind_prefix = if let Some(rel) = self.relation_path(&for_stmt.iter) {
                // `for line in self.line_ids:` — traverse + bind via the relation.
                self.traverses.push(rel.clone());
                Some(rel)
            } else {
                // `for r in <record-var>:`, `for r in self.filtered(...):` —
                // the binding of the iterated recordset, or none.
                self.binding_of(&for_stmt.iter)
            };
            self.rebind(&for_stmt.target, bind_prefix);
        } else if let Stmt::Raise(raise) = stmt
            && let Some(exc) = &raise.exc
            && let Expr::Call(call) = &**exc
            && let Some(name) = terminal_name(&call.func)
        {
            self.raises.push(name.to_string());
        } else if let Stmt::Assign(assign) = stmt {
            // `<record-var>.<f> = …` — a write; local assignment (target is
            // a bare `Name`, no record-var binding) is NOT a write.
            for target in &assign.targets {
                if let Some(field) = self.relation_path(target) {
                    self.writes.push(field.clone());
                    if self.is_or_guarded_default(&field, &assign.value) {
                        self.guarded_writes.push(field);
                    }
                }
            }
        } else if let Stmt::If(if_stmt) = stmt
            && let Some(field) = self.blank_guarded_field(&if_stmt.test)
        {
            // J1: `if not self.x: self.x = v` / `if self.x is None: self.x = v`.
            self.claim_guarded_write(&if_stmt.body, &field);
        }
        walk_stmt(self, stmt);
        // A local assignment rebinds its target names to what the right-hand
        // side denotes ([`Self::binding_of`]). It runs after the walk, so the
        // right-hand side is read through the old bindings, as Python
        // evaluates it: `move = move.parent_id` reads `parent_id` on the old
        // `move`. The walker reads statements in source order and does not
        // follow control flow, so a rebind inside one branch of an `if`
        // applies to everything after it.
        match stmt {
            Stmt::Assign(assign) => {
                let prefix = self.binding_of(&assign.value);
                for target in &assign.targets {
                    self.rebind(target, prefix.clone());
                }
            }
            Stmt::AnnAssign(assign) if let Some(value) = &assign.value => {
                let prefix = self.binding_of(value);
                self.rebind(&assign.target, prefix);
            }
            Stmt::AugAssign(assign) => {
                // `to_post |= other_moves` keeps the target's binding: in Odoo
                // a recordset set operation is of the left operand's model (see
                // `binding_of`); elsewhere only when the other side has it too.
                let set_op = matches!(
                    assign.op,
                    ast::Operator::Sub | ast::Operator::BitOr | ast::Operator::BitAnd
                );
                let target = self.binding_of(&assign.target);
                let keep = set_op
                    && target.as_ref().is_some_and(|target| {
                        self.keeps_left_binding(target)
                            || self.binding_of(&assign.value).as_ref() == Some(target)
                    });
                if !keep {
                    self.rebind(&assign.target, None);
                }
            }
            Stmt::With(with) => {
                for item in &with.items {
                    if let Some(vars) = &item.optional_vars {
                        self.rebind(vars, None);
                    }
                }
            }
            _ => {}
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        // A lambda's defaults are evaluated where it is written; only its
        // body is a scope of its own.
        if let Expr::Lambda(lambda) = expr {
            if let Some(parameters) = &lambda.parameters {
                self.visit_parameters(parameters);
            }
            self.nested += 1;
            self.visit_expr(&lambda.body);
            self.nested -= 1;
            return;
        }
        self.record_super_call(expr);
        // Only *load* reads of `<record-var>.<attr>` count — a store target
        // (`self.total = ...`) is a write, not a read.
        if let Expr::Attribute(attr) = expr
            && attr.ctx.is_load()
            && let Expr::Name(base) = &*attr.value
            && let Some(prefix) = self.record_vars.get(base.id.as_str())
        {
            self.reads.push(join_path(prefix, attr.attr.id.as_str()));
        } else if let Expr::Call(call) = expr
            && let Expr::Attribute(attr) = &*call.func
            && !ORM_MUTATORS.contains(&attr.attr.id.as_str())
            && let Expr::Name(base) = &*attr.value
            && self
                .record_vars
                .get(base.id.as_str())
                .is_some_and(String::is_empty)
        {
            // A call on the method's own recordset: `self._post(soft=False)`
            // → `"_post"`.
            self.self_calls.push(attr.attr.id.as_str().to_string());
        } else if let Expr::Call(call) = expr
            && let Expr::Attribute(attr) = &*call.func
            && ORM_MUTATORS.contains(&attr.attr.id.as_str())
        {
            // Closed-set ORM-mutator dispatch: `self.line_ids.unlink()` →
            // `"line_ids.unlink"`.
            let receiver = self.receiver_label(&attr.value);
            self.calls
                .push(format!("{receiver}.{}", attr.attr.id.as_str()));
            self.record_dict_writes(call, attr);
        }
        walk_expr(self, expr);
    }
}

/// Join a relation prefix and a member into a dotted path:
/// `("line_ids", "amount")` → `"line_ids.amount"`; `("", "rounding")` →
/// `"rounding"`.
fn join_path(prefix: &str, member: &str) -> String {
    if prefix.is_empty() {
        member.to_string()
    } else {
        format!("{prefix}.{member}")
    }
}

/// The terminal identifier of a callee expression: `f` for `f(...)`,
/// `attr` for `a.b.attr(...)`. Used for decorator names and raised types.
fn terminal_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Name(n) => Some(n.id.as_str()),
        Expr::Attribute(a) => Some(a.attr.id.as_str()),
        _ => None,
    }
}

/// Whether `call` is a call of the builtin `super`.
fn is_super(call: &ast::ExprCall) -> bool {
    matches!(&*call.func, Expr::Name(name) if name.id.as_str() == "super")
}

/// The address of an AST node, to recognise the same node when the walk
/// reaches it again.
fn node_address(call: &ast::ExprCall) -> usize {
    std::ptr::from_ref(call) as usize
}

/// A dotted name as written (`models.Model`, `AccountMove`), or `None` for
/// any other expression.
fn dotted_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Name(name) => Some(name.id.to_string()),
        Expr::Attribute(attr) => Some(format!("{}.{}", dotted_name(&attr.value)?, attr.attr.id)),
        _ => None,
    }
}

/// Order-preserving de-duplication.
fn dedup<T: Clone + Eq + std::hash::Hash>(values: Vec<T>) -> Vec<T> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|v| seen.insert(v.clone()))
        .collect()
}
