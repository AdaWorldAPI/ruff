//! `ruff_python_spo` — the Odoo/Python SPO frontend.
//!
//! This is the Python sibling of `ruff_ruby_spo`. Its ONLY job is to read an
//! Odoo model's Python AST (via `ruff_python_parser`) and fill a
//! [`ruff_spo_triplet::ModelGraph`]; [`ruff_spo_triplet::expand`] then yields
//! the same SPO triple shape every other frontend produces, and OGAR's
//! `ogar-from-ruff` lifts the same `ModelGraph` into `ogar_vocab::Class`.
//!
//! # What it extracts (the core-7 predicates)
//!
//! | Odoo construct                          | IR field             | predicate            |
//! | ---                                     | ---                  | ---                  |
//! | `class X(models.Model)` + `_name='a.b'` | [`Model::name`]      | `rdf:type ObjectType`|
//! | `x = fields.K(...)`                      | [`Field::name`]      | `rdf:type Property`  |
//! | `compute='_compute_x'`                  | [`Field::emitted_by`]| `emitted_by`         |
//! | `@api.depends('a','b')` on the computer | [`Field::depends_on`]| `depends_on` (fan-out)|
//! | `def m(self)`                           | [`Function::name`]   | `rdf:type Function` + `has_function` |
//! | `raise UserError(...)`                  | [`Function::raises`] | `raises` (`exc:`)    |
//! | `self.attr` / `record.attr`             | [`Function::reads`]  | `reads_field`        |
//! | `for r in self.line_ids:`               | [`Function::traverses`]| `traverses_relation`|
//! | `self.attr = …` / `record.attr = …`     | [`Function::writes`] | `writes_field`       |
//! | write guarded by a blank/`None` test (J1)| [`Function::guarded_writes`]| `writes_if_blank` |
//! | `self.create/write/unlink/…(…)`         | [`Function::calls`]  | `calls`              |
//! | `self._post(…)` (any other own-recordset call) | [`Function::self_calls`] | none (struct field only) |
//! | `super().write(…)`, `super(C, self).m(…)`, `C.m(self, …)` | [`Function::super_calls`] | none (struct field only) |
//!
//! Odoo relations carry their cardinality too: `target` (comodel),
//! `inverse_name` (One2many inverse), and `relation_kind`
//! (`many2one`/`one2many`/`many2many`) — the last separates a Many2one
//! (scalar FK) from a Many2many (join table), which `target`/`inverse_name`
//! alone cannot. `_inherit` edges now lower to `inherits_from` (reusing the
//! existing cross-frontend [`ruff_spo_triplet::Predicate::InheritsFrom`] +
//! the frontend-agnostic [`Model::inherits`] carrier) — a genuine `_inherit`
//! (the model declares its own `_name` and inherits behaviour/fields from a
//! *different* parent) becomes an `is_a` edge; a bare-`_inherit` reopen (no
//! `_name`, so `_inherit` IS the model identity) does not self-edge. Selection
//! enums (`selection_value`) still need a predicate variant the closed
//! `Predicate` enum does not yet carry — a remaining follow-up.
//!
//! Model names are normalised dot→underscore (`account.move` → `account_move`)
//! so the IRI dot is unambiguously the model↔member separator.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use ruff_python_ast::{self as ast, Expr};
use ruff_spo_triplet::{Field, Function, Model, ModelGraph, NoColumn, SuperCall};

mod drill;
mod functions;
mod navigation;
mod odoo_nav;
mod odoo_quad;
mod odoo_regions;
mod odoo_views;
mod parse;
mod plain;
mod templates;
mod walk;

pub use drill::{
    CandidateRow, CrossCorpusRow, RatificationReport, RowScope, classify_across_corpora, propose,
    ratify_optional_unwrap,
};
pub use navigation::{
    NavScanReport, NavVocab, PyNavEdge, extract_nav_edges, extract_nav_edges_with_report,
};
pub use odoo_nav::{
    OdooNavEdge, OdooNavScanReport, extract_odoo_nav_edges, extract_odoo_nav_edges_with_report,
};
pub use odoo_quad::extract_menu_quads;
pub use odoo_regions::{
    REGION_CONTAINERS, RegionFact, extract_odoo_view_regions, extract_regions_from_source,
    region_triples,
};
pub use odoo_views::{
    OdooViewScanReport, extract_odoo_view_field_sets, extract_odoo_view_field_sets_with_report,
};
pub use plain::{
    PlainDrillConfig, PlainResidual, PlainResidualReason, extract_plain, extract_plain_from_source,
    extract_plain_from_source_with_config, extract_plain_from_source_with_residuals,
    extract_plain_tree_with_config, extract_plain_with_residuals,
};
pub use templates::{
    ViewFieldSet, ViewScanReport, ViewTarget, extract_template_field_sets,
    extract_template_field_sets_with_report,
};

/// The IRI namespace prefix for every Odoo subject/object.
pub const NAMESPACE: &str = "odoo";

/// One class extracted from the AST, before the compute→depends join and the
/// model-name resolution that [`build_graph`] performs.
pub(crate) struct RawClass {
    /// The `_name = '...'` value, if declared (dotted, e.g. `account.move`).
    pub name: Option<String>,
    /// The `_inherit` value(s), normalised to a list (dotted).
    pub inherits: Vec<String>,
    /// Field declarations (`x = fields.K(...)`).
    pub fields: Vec<RawField>,
    /// Method declarations (`def ...`).
    pub methods: Vec<RawMethod>,
    /// Ordinal of the source file the class was parsed from, in the order the
    /// files were read (`0` for a single source string). Within one file,
    /// source order is the order Odoo applies declarations; across files that
    /// order depends on addon loading, which the walk does not know.
    pub source: usize,
    /// Whether Odoo manages the model's table (`_auto`): the assigned value,
    /// else `False` for a class defining an `AbstractModel` and `True` for any
    /// other defining class, and [`BoolKwarg::Absent`] for a reopen.
    pub auto: BoolKwarg,
}

/// A boolean keyword argument of a field declaration, as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoolKwarg {
    /// The keyword is not given.
    Absent,
    /// The keyword is given, but not as a `True`/`False` literal
    /// (`required=lambda self: ...`, `store=STORE`).
    Opaque,
    /// The keyword is given as a boolean literal.
    Literal(bool),
}

impl BoolKwarg {
    /// Read keyword `name` of a field constructor call. A keyword that is not
    /// named but may come from a `**mapping` expansion is [`Self::Opaque`]:
    /// the walker does not resolve the mapping, so it cannot say it is absent.
    pub(crate) fn of(call: &ast::ExprCall, name: &str) -> Self {
        match call.arguments.find_keyword(name) {
            None if call.arguments.keywords.iter().any(|kw| kw.arg.is_none()) => Self::Opaque,
            None => Self::Absent,
            Some(kw) => bool_literal(&kw.value).map_or(Self::Opaque, Self::Literal),
        }
    }

    /// Read a `compute=` or `related=` keyword as whether it enables the
    /// feature: a non-empty string or a lambda enables it, `False`, `None`
    /// or `''` disables it (a reopen's `compute=False` switches off an
    /// inherited computation), and any other expression is [`Self::Opaque`].
    pub(crate) fn enabling_of(call: &ast::ExprCall, name: &str) -> Self {
        match call.arguments.find_keyword(name) {
            None if call.arguments.keywords.iter().any(|kw| kw.arg.is_none()) => Self::Opaque,
            None => Self::Absent,
            Some(kw) => match &kw.value {
                Expr::StringLiteral(s) => Self::Literal(!s.value.to_str().is_empty()),
                Expr::Lambda(_) => Self::Literal(true),
                Expr::NoneLiteral(_) => Self::Literal(false),
                Expr::BooleanLiteral(b) => Self::Literal(b.value),
                _ => Self::Opaque,
            },
        }
    }

    /// Read a keyword such as `digits=` as whether it is set to a value:
    /// `None` leaves it unset, a number, boolean, string or tuple literal or a
    /// lambda sets it (Odoo's `digits=False` is NUMERIC without a precision), and any other expression (a name, call, conditional or
    /// subscript, any of which may evaluate to `None`) is [`Self::Opaque`].
    pub(crate) fn setting_of(call: &ast::ExprCall, name: &str) -> Self {
        match call.arguments.find_keyword(name) {
            None if call.arguments.keywords.iter().any(|kw| kw.arg.is_none()) => Self::Opaque,
            None => Self::Absent,
            Some(kw) => Self::setting(&kw.value),
        }
    }

    /// Whether a value given for a keyword such as `digits=` sets it, as
    /// [`Self::setting_of`] reads it.
    pub(crate) fn setting(value: &Expr) -> Self {
        match value {
            Expr::NoneLiteral(_) => Self::Literal(false),
            Expr::NumberLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::StringLiteral(_)
            | Expr::Tuple(_)
            | Expr::Lambda(_) => Self::Literal(true),
            _ => Self::Opaque,
        }
    }

    /// The literal value, if the keyword is a literal.
    pub(crate) fn literal(self) -> Option<bool> {
        match self {
            Self::Literal(value) => Some(value),
            Self::Absent | Self::Opaque => None,
        }
    }
}

/// One `x = fields.K(...)` declaration. Only the bits the core-7 needs.
pub(crate) struct RawField {
    /// Field name.
    pub name: String,
    /// The `compute='_compute_x'` method name, if any.
    pub compute: Option<String>,
    /// Relational comodel (raw dotted, e.g. `res.partner`), if relational.
    pub target: Option<String>,
    /// One2many inverse field name, if applicable.
    pub inverse_name: Option<String>,
    /// Relational cardinality, lowercased (`many2one` / `one2many` /
    /// `many2many`), if relational.
    pub relation_kind: Option<String>,
    /// Scalar field constructor, lowercased (`char` / `integer` / `float`
    /// / `monetary` / `boolean` / `date` / `datetime` / `selection` / …).
    /// `None` for relational fields (their kind rides `relation_kind`).
    pub field_type: Option<String>,
    /// The `store=` kwarg. A non-literal `store=` leaves storage unknown,
    /// never "not set".
    pub stored: BoolKwarg,
    /// The `required=` kwarg. A reopen's non-literal `required=` still
    /// overrides an earlier literal.
    pub required: BoolKwarg,
    /// The `attachment=` kwarg. A Binary or Image field defaults to
    /// `attachment=True`: its value lives in `ir.attachment`, not a column.
    pub attachment: BoolKwarg,
    /// Whether `digits=` sets a precision; see [`BoolKwarg::setting_of`].
    pub digits: BoolKwarg,
    /// Whether `related=` enables a relation (Odoo does not store a related
    /// field by default); see [`BoolKwarg::enabling_of`].
    pub related: BoolKwarg,
    /// Whether `compute=` enables a computation. `compute` holds only a
    /// method name given as a string; Odoo also takes a callable, which is a
    /// computed (by default unstored) field all the same, and `compute=False`
    /// switches an inherited computation off.
    pub computed: BoolKwarg,
}

/// One `def ...` declaration with its extracted body facts.
pub(crate) struct RawMethod {
    /// Method name.
    pub name: String,
    /// `@api.depends('a','b')` field-path args (dotted, verbatim).
    pub depends: Vec<String>,
    /// `@api.constrains('a','b')` trigger-field-paths (dotted, verbatim).
    pub constrains: Vec<String>,
    /// `@api.onchange('a','b')` trigger-field-paths (dotted, verbatim).
    pub onchange: Vec<String>,
    /// `self.attr` / record-var attribute reads in the body.
    pub reads: Vec<String>,
    /// Exception type names raised in the body.
    pub raises: Vec<String>,
    /// Relation names traversed by `for r in self.rel:` loops.
    pub traverses: Vec<String>,
    /// Own-field store targets (`self.<f> = …` / `<record-var>.<f> = …`).
    pub writes: Vec<String>,
    /// The J1 subset of `writes` guarded by a blank/`None` test (or an
    /// `x or default` RHS) on the same field. Always ⊆ `writes`.
    pub guarded_writes: Vec<String>,
    /// Closed-set ORM-mutator dispatches (`create`/`write`/`unlink`/…), as
    /// `"<receiver>.<method>"`.
    pub calls: Vec<String>,
    /// Methods called on the method's own recordset (`self._post()`), as
    /// written; see `functions.rs`.
    pub self_calls: Vec<String>,
    /// Calls into an inherited implementation (`super().write(vals)`), as
    /// written; see `functions.rs`.
    pub super_calls: Vec<SuperCall>,
}

/// Extract a [`ModelGraph`] from a single Python source string.
///
/// A source that fails to parse contributes nothing (returns an empty graph),
/// mirroring the existing Odoo extractor's silent-skip invariant.
#[must_use]
pub fn extract_from_source(source: &str) -> ModelGraph {
    build_graph(&parse::parse_source(source), NAMESPACE)
}

/// Extract a [`ModelGraph`] from a source tree (recursively reads `*.py`),
/// using the given namespace.
#[must_use]
pub fn extract_with(root: &Path, namespace: &str) -> ModelGraph {
    let mut classes = Vec::new();
    collect_py(root, &mut classes, &mut 0);
    build_graph(&classes, namespace)
}

/// Extract a [`ModelGraph`] from a source tree under the default [`NAMESPACE`].
#[must_use]
pub fn extract(root: &Path) -> ModelGraph {
    extract_with(root, NAMESPACE)
}

/// Convenience: expand a graph and serialise it to ndjson ready for the SPO
/// store / od-ontology corpus.
#[must_use]
pub fn to_ndjson(graph: &ModelGraph) -> String {
    ruff_spo_triplet::to_ndjson(&ruff_spo_triplet::expand(graph))
}

/// Recursively collect every parseable class under `dir`, tagging each with
/// the ordinal of the file it came from (`next_source` counts files read).
fn collect_py(dir: &Path, out: &mut Vec<RawClass>, next_source: &mut usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_py(&path, out, next_source);
        } else if path.extension().is_some_and(|e| e == "py")
            && let Ok(src) = fs::read_to_string(&path)
        {
            let source = *next_source;
            *next_source += 1;
            out.extend(parse::parse_source(&src).into_iter().map(|mut class| {
                class.source = source;
                class
            }));
        }
    }
}

/// Resolve a class's model identity: `_name` if present, else the first
/// `_inherit` (the extension idiom). Returns the underscore-normalised name.
fn resolve_name(class: &RawClass) -> Option<String> {
    class
        .name
        .clone()
        .or_else(|| class.inherits.first().cloned())
        .map(|dotted| dotted.replace('.', "_"))
}

/// Per-model accumulator: the raw fields + methods (borrowed from the input
/// classes) plus the deduped inherit-parent set, each class's `_auto`, and the
/// parents in declared order (Odoo's precedence: the first-listed parent
/// wins), keyed by resolved model name in [`build_graph`]'s phase 1.
type ModelAccum<'a> = (
    Vec<(usize, &'a RawField)>,
    Vec<&'a RawMethod>,
    BTreeSet<String>,
    Vec<BoolKwarg>,
    Vec<String>,
);

/// What one model's declarations of one field establish about an attribute.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Decided {
    /// No declaration writes it: Odoo's default applies, or an inherited value.
    Unwritten,
    /// Every file that writes it ends on this value (a literal, or
    /// [`BoolKwarg::Opaque`]).
    Known(BoolKwarg),
    /// Files end on different values; the winner depends on addon load order,
    /// which the walk does not know.
    Contested,
}

/// One overridable attribute, as the last value each source file writes.
/// Within a file a later declaration replaces an earlier one, so only each
/// file's final word is compared.
#[derive(Default)]
struct Written(BTreeMap<usize, BoolKwarg>);

impl Written {
    fn write(&mut self, source: usize, value: BoolKwarg) {
        if value != BoolKwarg::Absent {
            self.0.insert(source, value);
        }
    }

    fn decided(&self) -> Decided {
        let mut finals = self.0.values();
        match finals.next() {
            None => Decided::Unwritten,
            Some(first) if finals.all(|v| v == first) => Decided::Known(*first),
            Some(_) => Decided::Contested,
        }
    }
}

/// The attributes one model's declarations give one field, before inheritance.
#[derive(Clone, Copy)]
struct FieldEffect<'a> {
    required: Decided,
    stored: Decided,
    attachment: Decided,
    digits: Decided,
    /// Whether `compute=` enables a computation.
    computed: Decided,
    /// Whether `related=` enables a relation.
    related: Decided,
    /// A One2many or Many2many.
    multi: bool,
    /// A Binary or Image field.
    binary: bool,
    /// The field's constructor across the model's declarations.
    kind: Kind<'a>,
    /// Set once [`Self::inherit`] has met an ancestor of an incompatible
    /// type: Odoo clears the collected attributes at a type change, so
    /// nothing from older ancestors carries over past it.
    sealed: bool,
}

/// The constructor (`char`, `many2one`, ...) the declarations of one field use.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind<'a> {
    /// No declaration names a known constructor.
    Unknown,
    /// Every declaration that names one names this.
    One(&'a str),
    /// Declarations name different constructors. Odoo discards a field's
    /// collected attributes when an override changes its type, and across
    /// files which one comes last is not known.
    Mixed,
}

impl<'a> Kind<'a> {
    fn add(self, kind: Option<&'a str>) -> Self {
        match (self, kind) {
            (k, None) => k,
            (Kind::Unknown, Some(k)) => Kind::One(k),
            (Kind::One(a), Some(b)) if a == b => Kind::One(a),
            _ => Kind::Mixed,
        }
    }
}

impl<'a> FieldEffect<'a> {
    /// Fill what this model leaves unwritten from an ancestor's declaration of
    /// the same field: a model that sets both `_name` and `_inherit` copies the
    /// parent's field and overrides only the attributes it writes.
    fn inherit(mut self, parent: FieldEffect<'a>) -> Self {
        // Types that do not match, or are not established on either side,
        // leave open which of the parent's attributes carry over: an override
        // that changes the type keeps none of them, while a parent whose own
        // declarations mix types may still pass on those of a compatible one.
        // So an attribute the parent writes and the child does not becomes
        // contested, and claims nothing; one the parent leaves unwritten stays
        // unwritten.
        // Once an incompatible ancestor has been met, older ancestors are
        // behind a type change and are treated the same way.
        let compatible = !self.sealed
            && self.kind == parent.kind
            && !matches!(self.kind, Kind::Unknown | Kind::Mixed);
        for (own, theirs) in [
            (&mut self.required, parent.required),
            (&mut self.stored, parent.stored),
            (&mut self.attachment, parent.attachment),
            (&mut self.digits, parent.digits),
            (&mut self.computed, parent.computed),
            (&mut self.related, parent.related),
        ] {
            if *own == Decided::Unwritten && theirs != Decided::Unwritten {
                *own = if compatible {
                    theirs
                } else {
                    Decided::Contested
                };
            }
        }
        if !compatible {
            self.sealed = true;
            return self;
        }
        self.multi |= parent.multi;
        self.binary |= parent.binary;
        self
    }

    /// Whether the field is computed or related: `Some(true)` when either is
    /// established as enabled, `Some(false)` when both are established as
    /// absent or switched off, `None` when that is not known.
    fn derived(self) -> Option<bool> {
        let enabled = |d: Decided| match d {
            Decided::Unwritten | Decided::Known(BoolKwarg::Literal(false)) => Some(false),
            Decided::Known(BoolKwarg::Literal(true)) => Some(true),
            Decided::Known(BoolKwarg::Absent | BoolKwarg::Opaque) | Decided::Contested => None,
        };
        match (enabled(self.computed), enabled(self.related)) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        }
    }

    /// Whether the field is stored, when that is established: the default
    /// when nothing writes `store=` (not stored for a computed or related
    /// field), or a literal every file agrees on.
    fn stored(self) -> Option<bool> {
        match self.stored {
            Decided::Unwritten => self.derived().map(|derived| !derived),
            Decided::Known(BoolKwarg::Literal(stored)) => Some(stored),
            Decided::Known(BoolKwarg::Absent | BoolKwarg::Opaque) | Decided::Contested => None,
        }
    }

    /// Whether the field is a `NOT NULL` column on its model's own table.
    fn not_null(self) -> bool {
        // A column is claimed only where storage is established; an unknown
        // `store=`, `compute=` or `related=` claims nothing.
        let stored = self.stored() == Some(true);
        // A Binary or Image field has a column only with attachment=False,
        // established the same way; Odoo's default stores it as an attachment.
        let in_table = !self.binary || self.attachment == Decided::Known(BoolKwarg::Literal(false));
        // Declarations of different types leave which attributes survive
        // undecided, so no requirement is claimed.
        let required =
            self.kind != Kind::Mixed && self.required == Decided::Known(BoolKwarg::Literal(true));
        !self.multi && stored && in_table && required
    }

    /// Why the field has no column on its model's own table, when that is
    /// established; `None` when it has one or when it is not known. Claims
    /// follow the same rules as [`Self::not_null`]: storage counts only when
    /// unwritten (the default) or a literal every file agrees on, and
    /// declarations of different types claim nothing.
    /// Whether `digits=` sets a precision, when that is established: a
    /// literal every file agrees on, or unset when no declaration writes it
    /// and the field is established as not related (a related field copies
    /// its target's precision, which this walk does not resolve).
    /// Declarations of different types claim nothing.
    fn digits(self) -> Option<bool> {
        if self.kind == Kind::Mixed {
            return None;
        }
        let unrelated = matches!(
            self.related,
            Decided::Unwritten | Decided::Known(BoolKwarg::Literal(false))
        );
        match self.digits {
            Decided::Unwritten => unrelated.then_some(false),
            Decided::Known(BoolKwarg::Literal(set)) => Some(set),
            Decided::Known(BoolKwarg::Absent | BoolKwarg::Opaque) | Decided::Contested => None,
        }
    }

    fn no_column(self) -> Option<NoColumn> {
        if self.kind == Kind::Mixed {
            return None;
        }
        if self.multi {
            return Some(NoColumn::Relation);
        }
        match self.stored() {
            None => return None,
            Some(false) if self.stored == Decided::Unwritten => return Some(NoColumn::Derived),
            Some(false) => return Some(NoColumn::NotStored),
            Some(true) => {}
        }
        let attached = matches!(
            self.attachment,
            Decided::Unwritten | Decided::Known(BoolKwarg::Literal(true))
        );
        (self.binary && attached).then_some(NoColumn::Attachment)
    }
}

/// The effective attributes of each field of one model, from all its own
/// declarations (the base class and every `_inherit` reopen). Each declaration
/// comes with the ordinal of the source file it was parsed from:
///
/// - `required`, `store` and `attachment` are each decided by the last
///   declaration that writes them, so a reopen's `required=False` (or a
///   non-literal `required=`) overrides an earlier `required=True`. "Last" is
///   only known within one file, where source order is the order Odoo applies
///   them. Across files the order depends on addon loading, which a directory
///   walk does not know, so each file's final value is compared: when files
///   end on different values the attribute is contested and no `NOT NULL` is
///   claimed. A non-literal `store=` leaves storage unknown, which also claims
///   nothing;
/// - `compute=` and `related=` are decided the same way, by whether they
///   enable the feature: a reopen's `compute=False` switches off an inherited
///   computation, and a non-literal value leaves it unknown, which claims
///   nothing.
///
/// [`FieldEffect::not_null`] then decides the column: a field has one on the
/// model's own table unless it is a One2many (the comodel's Many2one) or a
/// Many2many (a relation table), unless it is not stored (`store=False`
/// always, and by default a computed or related field: Odoo stores neither
/// unless told to), and unless it is a Binary or Image field kept as an
/// attachment (Odoo's default; only `attachment=False` gives it a column). It
/// is `NOT NULL` only when its effective `required` is the literal `True`.
fn odoo_field_effects<'a>(fields: &[(usize, &'a RawField)]) -> BTreeMap<&'a str, FieldEffect<'a>> {
    struct Effective<'a> {
        required: Written,
        stored: Written,
        attachment: Written,
        digits: Written,
        computed: Written,
        related: Written,
        multi: bool,
        binary: bool,
        kind: Kind<'a>,
    }
    impl Default for Effective<'_> {
        fn default() -> Self {
            Effective {
                required: Written::default(),
                stored: Written::default(),
                attachment: Written::default(),
                digits: Written::default(),
                computed: Written::default(),
                related: Written::default(),
                multi: false,
                binary: false,
                kind: Kind::Unknown,
            }
        }
    }
    let mut eff: BTreeMap<&str, Effective<'a>> = BTreeMap::new();
    for (source, f) in fields {
        let e = eff.entry(f.name.as_str()).or_default();
        e.required.write(*source, f.required);
        e.stored.write(*source, f.stored);
        e.attachment.write(*source, f.attachment);
        e.digits.write(*source, f.digits);
        e.binary |= matches!(f.field_type.as_deref(), Some("binary" | "image"));
        e.computed.write(*source, f.computed);
        e.related.write(*source, f.related);
        e.multi |= matches!(f.relation_kind.as_deref(), Some("one2many" | "many2many"));
        e.kind = e
            .kind
            .add(f.field_type.as_deref().or(f.relation_kind.as_deref()));
    }
    eff.into_iter()
        .map(|(name, e)| {
            (
                name,
                FieldEffect {
                    required: e.required.decided(),
                    stored: e.stored.decided(),
                    attachment: e.attachment.decided(),
                    digits: e.digits.decided(),
                    computed: e.computed.decided(),
                    related: e.related.decided(),
                    multi: e.multi,
                    binary: e.binary,
                    kind: e.kind,
                    sealed: false,
                },
            )
        })
        .collect()
}

/// The ancestors of `model` in the harvest, in precedence order: nearest
/// first, and among parents of one model in declared `_inherit` order, where
/// the first-listed parent takes precedence (breadth-first, each visited once,
/// so a misdeclared cycle terminates).
fn harvested_ancestors<'a>(
    model: &str,
    parents_of: &'a HashMap<String, Vec<String>>,
) -> Vec<&'a str> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut order = Vec::new();
    let mut queue: std::collections::VecDeque<&str> = parents_of
        .get(model)
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    while let Some(parent) = queue.pop_front() {
        if parent == model || !seen.insert(parent) {
            continue;
        }
        order.push(parent);
        if let Some(grand) = parents_of.get(parent) {
            queue.extend(grand.iter().map(String::as_str));
        }
    }
    order
}

/// Assemble raw classes into a [`ModelGraph`].
///
/// Classes that resolve to the same model (Odoo `_inherit` reopens across
/// files) are accumulated first, then each model's `compute`→`@api.depends`
/// join runs at the **model** level — so a computed field declared in one
/// reopen still gets the `depends_on` fan-out from its `_compute_*` method
/// even when the method lives in a sibling reopen (the per-(field × dep)
/// fan-out). Building the join per-class would drop those cross-reopen deps.
fn build_graph(classes: &[RawClass], namespace: &str) -> ModelGraph {
    // Phase 1: accumulate raw fields + methods + inherit-parents per resolved
    // model name. Inherit parents are the `_inherit` entries, dot→underscore
    // normalised, deduped (a `BTreeSet` also gives deterministic output), and
    // with the model's own name excluded — a bare-`_inherit` reopen resolves
    // its identity FROM `_inherit`, so `parent == model_name` is that reopen,
    // not an is_a edge.
    let mut by_model: HashMap<String, ModelAccum> = HashMap::new();
    for class in classes {
        let Some(model_name) = resolve_name(class) else {
            continue;
        };
        let entry = by_model.entry(model_name.clone()).or_default();
        entry
            .0
            .extend(class.fields.iter().map(|f| (class.source, f)));
        entry.1.extend(&class.methods);
        entry.3.push(class.auto);
        for parent in &class.inherits {
            let parent = parent.replace('.', "_");
            if parent != model_name {
                if !entry.4.contains(&parent) {
                    entry.4.push(parent.clone());
                }
                entry.2.insert(parent);
            }
        }
    }

    // Each model's own field attributes, and its parents, so that a model
    // that sets both `_name` and `_inherit` can take the attributes its
    // override leaves unwritten from the parent's declaration. A parent outside
    // the harvest contributes nothing.
    let effects: HashMap<String, BTreeMap<&str, FieldEffect>> = by_model
        .iter()
        .map(|(name, accum)| (name.clone(), odoo_field_effects(&accum.0)))
        .collect();
    let parents_of: HashMap<String, Vec<String>> = by_model
        .iter()
        .map(|(name, accum)| (name.clone(), accum.4.clone()))
        .collect();

    // Phase 2: build each model with a model-level compute→depends join.
    let models = by_model
        .into_iter()
        .map(|(name, (fields, methods, inherits, autos, _))| {
            let depends_by_method: HashMap<&str, &Vec<String>> = methods
                .iter()
                .map(|m| (m.name.as_str(), &m.depends))
                .collect();
            // Odoo creates columns and their constraints only for a model it
            // manages (`_auto`): an AbstractModel, or a SQL-view model with
            // `_auto = False`, gets no NOT NULL from `required=`, and no
            // column to be absent from. A model seen only through reopens is
            // taken as managed.
            let managed = autos
                .iter()
                .all(|a| matches!(a, BoolKwarg::Absent | BoolKwarg::Literal(true)));
            let effective: HashMap<&str, FieldEffect> = if managed {
                let ancestors = harvested_ancestors(&name, &parents_of);
                effects[&name]
                    .iter()
                    .map(|(field, own)| {
                        let effective = ancestors
                            .iter()
                            .filter_map(|a| effects.get(*a)?.get(field))
                            .fold(*own, |acc, parent| acc.inherit(*parent));
                        (*field, effective)
                    })
                    .collect()
            } else {
                HashMap::new()
            };
            let effect = |field: &str| effective.get(field).copied();
            Model {
                fields: fields
                    .iter()
                    .map(|(_, f)| Field {
                        name: f.name.clone(),
                        emitted_by: f.compute.clone(),
                        depends_on: f
                            .compute
                            .as_deref()
                            .and_then(|m| depends_by_method.get(m))
                            .map(|deps| (*deps).clone())
                            .unwrap_or_default(),
                        target: f.target.clone(),
                        inverse_name: f.inverse_name.clone(),
                        relation_kind: f.relation_kind.clone(),
                        field_type: f.field_type.clone(),
                        not_null: effect(&f.name)
                            .is_some_and(FieldEffect::not_null)
                            .then_some(true),
                        stored: f.stored.literal(),
                        no_column: effect(&f.name).and_then(FieldEffect::no_column),
                        digits: effect(&f.name).and_then(FieldEffect::digits),
                    })
                    .collect(),
                functions: methods
                    .iter()
                    .map(|m| Function {
                        name: m.name.clone(),
                        reads: m.reads.clone(),
                        raises: m.raises.clone(),
                        traverses: m.traverses.clone(),
                        constrains: m.constrains.clone(),
                        onchange: m.onchange.clone(),
                        // Command-shape facts (E-ACCIDENTAL-IMPERATIVE / OGAR
                        // F17): the write-side counterpart of reads/traverses.
                        // The Odoo compute path already carries its primary
                        // write target declaratively via `Field::emitted_by`;
                        // `writes` additionally captures every body-level
                        // store (defaults, cascading writes on other fields,
                        // …) that declaration doesn't see.
                        writes: m.writes.clone(),
                        guarded_writes: m.guarded_writes.clone(),
                        calls: m.calls.clone(),
                        self_calls: m.self_calls.clone(),
                        // Ruby-arm fact, no Python analogue.
                        receiver_reads: Vec::new(),
                        super_calls: m.super_calls.clone(),
                    })
                    .collect(),
                name,
                inherits: inherits.into_iter().collect(),
                ..Default::default()
            }
        })
        .collect();

    ModelGraph {
        namespace: namespace.to_string(),
        models,
    }
}

/// Pull the string value out of a string-literal expression.
pub(crate) fn expr_str(expr: &Expr) -> Option<String> {
    if let Expr::StringLiteral(s) = expr {
        Some(s.value.to_str().to_string())
    } else {
        None
    }
}

/// The bare identifier of a `Name` expression.
pub(crate) fn name_id(expr: &Expr) -> Option<&str> {
    if let Expr::Name(n) = expr {
        Some(n.id.as_str())
    } else {
        None
    }
}

/// Pull the boolean value out of a boolean-literal expression.
pub(crate) fn bool_literal(expr: &Expr) -> Option<bool> {
    if let Expr::BooleanLiteral(b) = expr {
        Some(b.value)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruff_spo_triplet::SuperCallKind::{
        self, Cooperative, Dynamic, Explicit, OtherMethod, ParentInvocation,
    };
    use ruff_spo_triplet::{Triple, expand};

    fn has(triples: &[Triple], s: &str, p: &str, o: &str) -> bool {
        triples.iter().any(|t| t.s == s && t.p == p && t.o == o)
    }

    // Real Odoo 19 fixture: addons/account/models/account_cash_rounding.py.
    const CASH_ROUNDING: &str = r#"
from odoo import models, fields, api, _
from odoo.exceptions import ValidationError


class AccountCashRounding(models.Model):
    _name = 'account.cash.rounding'
    _description = 'Account Cash Rounding'
    _check_company_auto = True

    name = fields.Char(string='Name', translate=True, required=True)
    rounding = fields.Float(string='Rounding Precision', required=True, default=0.01)
    strategy = fields.Selection([('biggest_tax', 'Modify tax amount'), ('add_invoice_line', 'Add a rounding line')],
        string='Rounding Strategy', default='add_invoice_line', required=True)
    profit_account_id = fields.Many2one('account.account', string='Profit Account', ondelete='restrict')
    loss_account_id = fields.Many2one('account.account', string='Loss Account', ondelete='restrict')
    rounding_method = fields.Selection(string='Rounding Method', required=True,
        selection=[('UP', 'Up'), ('DOWN', 'Down'), ('HALF-UP', 'Nearest')], default='HALF-UP')

    @api.constrains('rounding')
    def validate_rounding(self):
        for record in self:
            if record.rounding <= 0:
                raise ValidationError(_("Please set a strictly positive rounding value."))

    def round(self, amount):
        return float_round(amount, precision_rounding=self.rounding, rounding_method=self.rounding_method)

    def compute_difference(self, currency, amount):
        amount = currency.round(amount)
        difference = self.round(amount) - amount
        return currency.round(difference)
"#;

    /// Each reason a field has no column, paired with the shape next to it
    /// that has one (or whose storage is not known), so no reason passes by
    /// matching every field.
    #[test]
    fn odoo_no_column_names_why_a_field_has_no_column() {
        let graph = extract_from_source(
            r#"
from odoo import models, fields

class Doc(models.Model):
    _name = 'x.doc'

    name = fields.Char()
    journal_id = fields.Many2one('x.journal')
    line_ids = fields.One2many('x.line', 'doc_id')
    tag_ids = fields.Many2many('x.tag')
    transient = fields.Char(store=False)
    store_opaque = fields.Char(store=STORE)
    partner_name = fields.Char(related='journal_id.name')
    kept_name = fields.Char(related='journal_id.name', store=True)
    derived = fields.Monetary(compute='_compute_derived')
    total = fields.Monetary(compute='_compute_total', store=True)
    shown = fields.Monetary(compute='_compute_shown', store=False)
    document = fields.Binary()
    attached = fields.Binary(attachment=True)
    blob = fields.Binary(attachment=False)
    blob_opaque = fields.Binary(attachment=USE_ATTACHMENT)
    binary_store_opaque = fields.Binary(store=STORE)
    retyped = fields.Char()
    compute_off = fields.Char(compute=False)
    related_off = fields.Char(related=None)
    compute_opaque = fields.Char(compute=COMPUTE)
    recomputed = fields.Char(compute='_compute_recomputed')

class DocReopen(models.Model):
    _inherit = 'x.doc'

    retyped = fields.Many2many('x.tag')
    recomputed = fields.Char(compute=False)

class Mixin(models.AbstractModel):
    _name = 'x.mixin'

    transient = fields.Char(store=False)

class MixedBase(models.Model):
    _name = 'x.mixed'

    value = fields.Integer()

class MixedReopen(models.Model):
    _inherit = 'x.mixed'

    value = fields.Char(store=True)

class MixedChild(models.Model):
    _name = 'x.mixed_child'
    _inherit = 'x.mixed'

    value = fields.Char(compute='_compute_value')

class CleanBase(models.Model):
    _name = 'x.clean'

    value = fields.Char()

class CleanChild(models.Model):
    _name = 'x.clean_child'
    _inherit = 'x.clean'

    value = fields.Char(compute='_compute_value')

class Grand(models.Model):
    _name = 'x.grand'

    value = fields.Char(store=False)
    kept = fields.Char(store=False)

class Parent(models.Model):
    _name = 'x.parent'
    _inherit = 'x.grand'

    value = fields.Integer()
    kept = fields.Char()

class Child(models.Model):
    _name = 'x.child'
    _inherit = 'x.parent'

    value = fields.Char()
    kept = fields.Char()
"#,
        );
        let no_column = |model: &str, field: &str| {
            graph
                .models
                .iter()
                .find(|m| m.name == model)
                .and_then(|m| m.fields.iter().find(|f| f.name == field))
                .unwrap_or_else(|| panic!("missing field {model}.{field}"))
                .no_column
        };
        let doc = |field: &str| no_column("x_doc", field);
        assert_eq!(doc("name"), None);
        assert_eq!(doc("journal_id"), None);
        assert_eq!(doc("line_ids"), Some(NoColumn::Relation));
        assert_eq!(doc("tag_ids"), Some(NoColumn::Relation));
        assert_eq!(doc("transient"), Some(NoColumn::NotStored));
        // A non-literal `store=` leaves storage unknown.
        assert_eq!(doc("store_opaque"), None);
        assert_eq!(doc("partner_name"), Some(NoColumn::Derived));
        assert_eq!(doc("kept_name"), None);
        assert_eq!(doc("derived"), Some(NoColumn::Derived));
        assert_eq!(doc("total"), None);
        assert_eq!(doc("shown"), Some(NoColumn::NotStored));
        assert_eq!(doc("document"), Some(NoColumn::Attachment));
        assert_eq!(doc("attached"), Some(NoColumn::Attachment));
        assert_eq!(doc("blob"), None);
        assert_eq!(doc("blob_opaque"), None);
        // Unknown storage claims no reason, not even the attachment default.
        assert_eq!(doc("binary_store_opaque"), None);
        // `compute=False` and `related=None` switch the feature off, so the
        // field has a column, as does one whose reopen switches off an
        // inherited computation; a non-literal `compute=` claims nothing.
        assert_eq!(doc("compute_off"), None);
        assert_eq!(doc("related_off"), None);
        assert_eq!(doc("recomputed"), None);
        assert_eq!(doc("compute_opaque"), None);
        // Declarations of different types claim nothing.
        assert_eq!(doc("retyped"), None);
        // An abstract model has no table, so nothing is claimed about it.
        assert_eq!(no_column("x_mixin", "transient"), None);
        // A parent whose declarations mix types may still pass on `store=True`
        // from its Char declaration, so the child's compute claims nothing;
        // through a parent of one type that writes no storage it is Derived.
        assert_eq!(no_column("x_mixed_child", "value"), None);
        assert_eq!(no_column("x_clean_child", "value"), Some(NoColumn::Derived));
        // An intermediate type change stops `store=False` from an older
        // ancestor; through declarations of one type it carries over.
        assert_eq!(no_column("x_child", "value"), None);
        assert_eq!(no_column("x_child", "kept"), Some(NoColumn::NotStored));
    }

    /// `digits=` is decided like `store=`: a value sets it, `None` unsets it,
    /// a name or a `**mapping` leaves it unknown, a reopen overrides it, a
    /// parent fills it in, and a type change or mixed types claim nothing.
    #[test]
    fn odoo_digits_is_decided_like_storage() {
        let graph = extract_from_source(
            r#"
from odoo import models, fields

class Rate(models.Model):
    _name = 'x.rate'

    plain = fields.Float()
    pair = fields.Float(digits=(16, 2))
    zero = fields.Float(digits=0)
    unfixed = fields.Float(digits=False)
    named = fields.Float(digits='Product Price')
    unset = fields.Float(digits=None)
    named_var = fields.Float(digits=PRECISION)
    conditional = fields.Float(digits=(16, 2) if ENABLED else None)
    looked_up = fields.Float(digits=OPTIONS.get('digits'))
    displayed = fields.Float(min_display_digits=2)
    displayed_none = fields.Float(min_display_digits=2, digits=None)
    positional = fields.Float('Amount', (16, 2))
    positional_none = fields.Float('Amount', None)
    positional_display = fields.Float('Amount', None, 2)
    starred = fields.Float(*ARGS)
    labelled = fields.Float('Amount')
    monetary_label = fields.Monetary('Amount', 'currency_id')
    mirrored = fields.Float(related='parent_id.amount', store=True)
    mirrored_set = fields.Float(related='parent_id.amount', digits=(16, 2))
    expanded = fields.Float(**OPTS)
    reopened = fields.Float()
    relaxed = fields.Float(digits=(16, 2))
    retyped = fields.Float(digits=(16, 2))

class RateReopen(models.Model):
    _inherit = 'x.rate'

    reopened = fields.Float(digits=(12, 6))
    relaxed = fields.Float(digits=None)
    retyped = fields.Integer()

class Child(models.Model):
    _name = 'x.rate_child'
    _inherit = 'x.rate'

    pair = fields.Float(string='Pair')
    plain = fields.Float(string='Plain')

class Grand(models.Model):
    _name = 'x.grand_rate'

    value = fields.Float(digits=(16, 2))

class Parent(models.Model):
    _name = 'x.parent_rate'
    _inherit = 'x.grand_rate'

    value = fields.Integer()

class Leaf(models.Model):
    _name = 'x.leaf_rate'
    _inherit = 'x.parent_rate'

    value = fields.Float()
"#,
        );
        let digits = |model: &str, field: &str| {
            graph
                .models
                .iter()
                .find(|m| m.name == model)
                .and_then(|m| m.fields.iter().find(|f| f.name == field))
                .unwrap_or_else(|| panic!("missing field {model}.{field}"))
                .digits
        };
        let rate = |field: &str| digits("x_rate", field);
        assert_eq!(rate("plain"), Some(false));
        assert_eq!(rate("pair"), Some(true));
        // Odoo stores any `digits` other than `None` as NUMERIC, `0` included.
        assert_eq!(rate("zero"), Some(true));
        assert_eq!(rate("unfixed"), Some(true));
        assert_eq!(rate("named"), Some(true));
        assert_eq!(rate("unset"), Some(false));
        assert_eq!(rate("named_var"), None);
        // A call or a conditional may evaluate to `None`.
        assert_eq!(rate("conditional"), None);
        assert_eq!(rate("looked_up"), None);
        // `min_display_digits=` without `digits=` sets `digits=False`, which
        // is not `None`; beside an explicit `digits=None` it is left open.
        assert_eq!(rate("displayed"), Some(true));
        assert_eq!(rate("displayed_none"), None);
        // Float takes `digits` and `min_display_digits` as its second and
        // third positional arguments; a starred argument may hold either. A
        // Monetary's second positional argument is its currency field.
        assert_eq!(rate("positional"), Some(true));
        assert_eq!(rate("positional_none"), Some(false));
        assert_eq!(rate("positional_display"), None);
        assert_eq!(rate("starred"), None);
        assert_eq!(rate("labelled"), Some(false));
        assert_eq!(rate("monetary_label"), Some(false));
        // A related field copies its target's precision unless it sets one.
        assert_eq!(rate("mirrored"), None);
        assert_eq!(rate("mirrored_set"), Some(true));
        assert_eq!(rate("expanded"), None);
        // A reopen in the same file sets or unsets it; a type change claims
        // nothing.
        assert_eq!(rate("reopened"), Some(true));
        assert_eq!(rate("relaxed"), Some(false));
        assert_eq!(rate("retyped"), None);
        // A child that does not write it takes the parent's value.
        assert_eq!(digits("x_rate_child", "pair"), Some(true));
        assert_eq!(digits("x_rate_child", "plain"), Some(false));
        // An intermediate type change stops an older ancestor's value.
        assert_eq!(digits("x_leaf_rate", "value"), None);
    }

    #[test]
    fn odoo_required_marks_a_column_not_null_only_where_a_column_exists() {
        let graph = extract_from_source(
            r#"
from odoo import models, fields

class Doc(models.Model):
    _name = 'x.doc'

    name = fields.Char(required=True)
    journal_id = fields.Many2one('x.journal', required=True)
    note = fields.Text(required=False)
    flexible = fields.Char(required=lambda self: self.env.context.get('strict'))
    plain = fields.Date()
    line_ids = fields.One2many('x.line', 'doc_id', required=True)
    tag_ids = fields.Many2many('x.tag', required=True)
    total = fields.Monetary(compute='_compute_total', store=True, required=True)
    shown = fields.Monetary(compute='_compute_shown', store=False, required=True)
    derived = fields.Monetary(compute='_compute_derived', required=True)
    transient = fields.Char(store=False, required=True)
    partner_name = fields.Char(related='journal_id.name', required=True)
    kept_name = fields.Char(related='journal_id.name', store=True, required=True)
    relaxed = fields.Char(required=True)
    tightened = fields.Char()
    opaque = fields.Char(required=True)
    store_opaque = fields.Char(required=True, store=STORE)
    lambda_compute = fields.Float(compute=lambda self: self._total(), required=True)
    lambda_stored = fields.Float(compute=lambda self: self._total(), store=True, required=True)
    lambda_unstored = fields.Float(compute=lambda self: self._total(), store=False, required=True)
    document = fields.Binary(required=True)
    logo = fields.Image(required=True)
    blob = fields.Binary(required=True, attachment=False)
    blob_opaque = fields.Binary(required=True, attachment=USE_ATTACHMENT)
    expanded = fields.Char(required=True, **OPTS)
    expanded_reopen = fields.Char(required=True)
    store_reopened = fields.Char(required=True, store=True)
    compute_off = fields.Char(compute=False, required=True)
    related_off = fields.Char(related='', required=True)
    compute_opaque = fields.Char(compute=COMPUTE, required=True)
    recomputed = fields.Char(compute='_compute_recomputed', required=True)

class DocReopen(models.Model):
    _inherit = 'x.doc'

    recomputed = fields.Char(compute=False)
    relaxed = fields.Char(required=False)
    tightened = fields.Char(required=True)
    opaque = fields.Char(required=lambda self: True)
    store_reopened = fields.Char(store=STORE)
    expanded_reopen = fields.Char(**{'required': False})
"#,
        );
        let t = expand(&graph);
        let not_null = |f: &str| has(&t, &format!("odoo:x_doc.{f}"), "column_not_null", "true");
        // required=True on a scalar and on a Many2one: both are columns here.
        assert!(not_null("name"));
        assert!(not_null("journal_id"));
        // required=False, a non-literal value and no keyword: nullable.
        assert!(!not_null("note"));
        assert!(!not_null("flexible"));
        assert!(!not_null("plain"));
        // A One2many and a Many2many have no column on this table.
        assert!(!not_null("line_ids"));
        assert!(!not_null("tag_ids"));
        // A compute has a column only with store=True (Odoo's default is not
        // to store it).
        assert!(not_null("total"));
        assert!(!not_null("shown"));
        assert!(!not_null("derived"));
        // An ordinary field with store=False has no column; a related field
        // has one only with store=True.
        assert!(!not_null("transient"));
        assert!(!not_null("partner_name"));
        assert!(not_null("kept_name"));
        // A switched-off compute or relation is an ordinary column, also when
        // a reopen switches off an inherited computation; a non-literal
        // `compute=` leaves storage unknown.
        assert!(not_null("compute_off"));
        assert!(not_null("related_off"));
        assert!(not_null("recomputed"));
        assert!(!not_null("compute_opaque"));
        // The last declaration that writes required= decides: a reopen can
        // relax, tighten, or make it non-literal (unknown, so nullable).
        assert!(!not_null("relaxed"));
        assert!(not_null("tightened"));
        assert!(!not_null("opaque"));
        // A non-literal store= leaves storage unknown, so no column is
        // claimed, on a fresh field and as a reopen over store=True.
        assert!(!not_null("store_opaque"));
        // A callable compute is a compute: stored only with store=True.
        assert!(!not_null("lambda_compute"));
        assert!(not_null("lambda_stored"));
        assert!(!not_null("lambda_unstored"));
        // Binary and Image fields are attachments by default; only a literal
        // attachment=False gives them a column.
        assert!(!not_null("document"));
        assert!(!not_null("logo"));
        assert!(not_null("blob"));
        assert!(!not_null("blob_opaque"));
        // A **mapping may supply store= or required=, so neither is absent.
        assert!(!not_null("expanded"));
        assert!(!not_null("expanded_reopen"));
        assert!(!not_null("store_reopened"));
    }

    /// A model with both `_name` and `_inherit` copies the parent's field and
    /// overrides only what it writes: the parent's `compute=` still makes the
    /// child's override computed (unstored unless it says `store=True`), and
    /// the parent's `required=True` still holds when the child does not write
    /// `required=`.
    #[test]
    fn odoo_required_takes_unwritten_attributes_from_the_parent_model() {
        let graph = extract_from_source(
            r#"
from odoo import models, fields

class Parent(models.Model):
    _name = 'x.parent'

    computed = fields.Char(compute='_compute_computed')
    stored_here = fields.Char(compute='_compute_stored_here')
    inherited_required = fields.Char(required=True)

class Child(models.Model):
    _name = 'x.child'
    _inherit = 'x.parent'

    computed = fields.Char(required=True)
    stored_here = fields.Char(required=True, store=True)
    inherited_required = fields.Char(string='Label')
"#,
        );
        let t = expand(&graph);
        let not_null = |f: &str| has(&t, &format!("odoo:x_child.{f}"), "column_not_null", "true");
        assert!(!not_null("computed"));
        assert!(not_null("stored_here"));
        assert!(not_null("inherited_required"));
    }

    /// Within one class body a second assignment replaces the first: Python
    /// rebinds the attribute before Odoo sees it, so nothing is merged.
    #[test]
    fn odoo_required_uses_the_last_assignment_in_a_class_body() {
        let graph = extract_from_source(
            r#"
from odoo import models, fields

class Doc(models.Model):
    _name = 'x.doc'

    rebound = fields.Char(required=True)
    rebound = fields.Char()
    tightened = fields.Char()
    tightened = fields.Char(required=True)
"#,
        );
        let t = expand(&graph);
        let not_null = |f: &str| has(&t, &format!("odoo:x_doc.{f}"), "column_not_null", "true");
        assert!(!not_null("rebound"));
        assert!(not_null("tightened"));
        let model = graph
            .models
            .iter()
            .find(|m| m.name == "x_doc")
            .expect("x_doc");
        assert_eq!(
            model.fields.iter().filter(|f| f.name == "rebound").count(),
            1,
            "one field per name per class"
        );
    }

    /// Odoo discards a field's collected attributes when an override changes
    /// its type, and resolves parents in declared `_inherit` order, the
    /// first-listed taking precedence.
    #[test]
    fn odoo_required_follows_type_changes_and_parent_order() {
        let graph = extract_from_source(
            r#"
from odoo import models, fields

class Doc(models.Model):
    _name = 'x.doc'

    retyped = fields.Char(required=True)

class DocReopen(models.Model):
    _inherit = 'x.doc'

    retyped = fields.Integer()

class Base(models.Model):
    _name = 'x.base'

    other_type = fields.Char(required=True)
    same_type = fields.Char(required=True)

class Derived(models.Model):
    _name = 'x.derived'
    _inherit = 'x.base'

    other_type = fields.Integer()
    same_type = fields.Char(string='Label')

class ZParent(models.Model):
    _name = 'z.parent'

    label = fields.Char(required=False)

class AParent(models.Model):
    _name = 'a.parent'

    label = fields.Char(required=True)

class Child(models.Model):
    _name = 'x.child'
    _inherit = ['z.parent', 'a.parent']

    label = fields.Char(string='Label')

class Reversed(models.Model):
    _name = 'x.reversed'
    _inherit = ['a.parent', 'z.parent']

    label = fields.Char(string='Label')
"#,
        );
        let t = expand(&graph);
        let not_null =
            |m: &str, f: &str| has(&t, &format!("odoo:{m}.{f}"), "column_not_null", "true");
        // A reopen that changes the type drops the earlier required=True.
        assert!(!not_null("x_doc", "retyped"));
        // A child of a different type keeps nothing of the parent's field; of
        // the same type it keeps required=True.
        assert!(!not_null("x_derived", "other_type"));
        assert!(not_null("x_derived", "same_type"));
        // The first-listed parent decides.
        assert!(!not_null("x_child", "label"));
        assert!(not_null("x_reversed", "label"));
    }

    /// Odoo creates a model's columns and constraints only when it manages the
    /// table (`_auto`): not for an `AbstractModel`, and not for a model with
    /// `_auto = False` (a SQL view) or a non-literal `_auto`.
    #[test]
    fn odoo_required_claims_no_column_on_an_unmanaged_model() {
        let graph = extract_from_source(
            r#"
from odoo import models, fields

class Report(models.Model):
    _name = 'x.report'
    _auto = False

    name = fields.Char(required=True)

class Mixin(models.AbstractModel):
    _name = 'x.mixin'

    name = fields.Char(required=True)

class Dynamic(models.Model):
    _name = 'x.dynamic'
    _auto = MANAGED

    name = fields.Char(required=True)

class Table(models.Model):
    _name = 'x.table'
    _auto = True

    name = fields.Char(required=True)

class Plain(models.Model):
    _name = 'x.plain'

    name = fields.Char(required=True)
"#,
        );
        let t = expand(&graph);
        let not_null =
            |model: &str| has(&t, &format!("odoo:{model}.name"), "column_not_null", "true");
        assert!(!not_null("x_report"));
        assert!(!not_null("x_mixin"));
        assert!(!not_null("x_dynamic"));
        assert!(not_null("x_table"));
        assert!(not_null("x_plain"));
    }

    /// Declarations in different files are ordered by addon loading, which a
    /// directory walk does not know. Where files disagree on `required=` or
    /// `store=`, no `NOT NULL` is claimed, whichever file the walk reads
    /// first; where they agree, or only one file writes the attribute, the
    /// value stands.
    #[test]
    fn odoo_required_across_files_is_decided_only_when_the_files_agree() {
        let root =
            std::env::temp_dir().join(format!("ruff_python_spo_not_null_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("base")).unwrap();
        fs::create_dir_all(root.join("ext")).unwrap();
        fs::write(
            root.join("base/doc.py"),
            r#"
from odoo import models, fields

class Doc(models.Model):
    _name = 'x.doc'

    contested = fields.Char(required=True)
    contested_back = fields.Char(required=False)
    agreed = fields.Char(required=True)
    stored_contested = fields.Char(store=True, required=True)
    tightened = fields.Char()
    settled = fields.Char(required=False)

class DocLater(models.Model):
    _inherit = 'x.doc'

    settled = fields.Char(required=True)
"#,
        )
        .unwrap();
        fs::write(
            root.join("ext/doc.py"),
            r#"
from odoo import models, fields

class DocReopen(models.Model):
    _inherit = 'x.doc'

    contested = fields.Char(required=False)
    contested_back = fields.Char(required=True)
    agreed = fields.Char(required=True)
    stored_contested = fields.Char(store=False)
    tightened = fields.Char(required=True)
    settled = fields.Char(required=True)
"#,
        )
        .unwrap();
        let t = expand(&extract(&root));
        let _ = fs::remove_dir_all(&root);
        let not_null = |f: &str| has(&t, &format!("odoo:x_doc.{f}"), "column_not_null", "true");
        // The files disagree, so the winner depends on load order: no claim.
        // The two fields disagree in opposite directions, so whichever file
        // the walk reads last, a last-declaration-wins rule would claim one.
        assert!(!not_null("contested"));
        assert!(!not_null("contested_back"));
        assert!(!not_null("stored_contested"));
        // The files agree, or only one of them writes required=.
        assert!(not_null("agreed"));
        assert!(not_null("tightened"));
        // One file overrides itself from False to True; files are compared
        // by their final values, so it agrees with the other file.
        assert!(not_null("settled"));
    }

    #[test]
    fn cash_rounding_model_fields_functions_and_raise() {
        let graph = extract_from_source(CASH_ROUNDING);
        let t = expand(&graph);

        // Model classified.
        assert!(has(
            &t,
            "odoo:account_cash_rounding",
            "rdf:type",
            "ogit:ObjectType"
        ));

        // Every field is a Property.
        for f in [
            "name",
            "rounding",
            "strategy",
            "profit_account_id",
            "loss_account_id",
            "rounding_method",
        ] {
            assert!(
                has(
                    &t,
                    &format!("odoo:account_cash_rounding.{f}"),
                    "rdf:type",
                    "ogit:Property"
                ),
                "missing Property for field {f}"
            );
            // Every field (scalar AND relational) carries the model→field
            // ownership edge, so soc_findings counts it as a data member.
            assert!(
                has(
                    &t,
                    "odoo:account_cash_rounding",
                    "has_field",
                    &format!("odoo:account_cash_rounding.{f}")
                ),
                "missing has_field ownership edge for field {f}"
            );
        }

        // Every method is a Function and belongs to the model.
        for m in ["validate_rounding", "round", "compute_difference"] {
            assert!(
                has(
                    &t,
                    &format!("odoo:account_cash_rounding.{m}"),
                    "rdf:type",
                    "ogit:Function"
                ),
                "missing Function for {m}"
            );
            assert!(
                has(
                    &t,
                    "odoo:account_cash_rounding",
                    "has_function",
                    &format!("odoo:account_cash_rounding.{m}")
                ),
                "missing has_function for {m}"
            );
        }

        // The guard raises ValidationError, namespaced exc:.
        assert!(has(
            &t,
            "odoo:account_cash_rounding.validate_rounding",
            "raises",
            "exc:ValidationError"
        ));

        // Scalar fields carry their Odoo constructor as `field_type`, so a
        // downstream lift can upgrade an untyped scalar into a concrete
        // typed wrapper (Char→str, Float→float, Selection→selection).
        assert!(has(
            &t,
            "odoo:account_cash_rounding.name",
            "field_type",
            "char"
        ));
        assert!(has(
            &t,
            "odoo:account_cash_rounding.rounding",
            "field_type",
            "float"
        ));
        assert!(has(
            &t,
            "odoo:account_cash_rounding.strategy",
            "field_type",
            "selection"
        ));
        // …but relational fields do NOT — their kind rides `relation_kind`,
        // so the two predicates never double-emit for one field.
        assert!(!t.iter().any(
            |tr| tr.s == "odoo:account_cash_rounding.profit_account_id" && tr.p == "field_type"
        ));

        // Many2one comodels surface as `target` (raw dotted, not an IRI).
        assert!(has(
            &t,
            "odoo:account_cash_rounding.profit_account_id",
            "target",
            "account.account"
        ));
        assert!(has(
            &t,
            "odoo:account_cash_rounding.loss_account_id",
            "target",
            "account.account"
        ));
        // …and carry their cardinality so a Many2one can't be mistaken for a
        // Many2many (both are target-only, no inverse).
        assert!(has(
            &t,
            "odoo:account_cash_rounding.profit_account_id",
            "relation_kind",
            "many2one"
        ));

        // `for record in self: record.rounding` → a read on the loop-bound record.
        assert!(has(
            &t,
            "odoo:account_cash_rounding.validate_rounding",
            "reads_field",
            "odoo:account_cash_rounding.rounding"
        ));

        // No compute fields → no emitted_by edges.
        assert!(!t.iter().any(|tr| tr.p == "emitted_by"));

        // The ndjson round-trips through the closed-vocab parser.
        let nd = to_ndjson(&graph);
        let parsed = ruff_spo_triplet::from_ndjson(&nd).expect("ndjson round-trips");
        assert_eq!(parsed, t);
    }

    // Synthetic model exercising the compute→depends join + traverse.
    const COMPUTE: &str = r#"
from odoo import models, fields, api


class Foo(models.Model):
    _name = 'x.foo'
    tax = fields.Float()
    total = fields.Monetary(compute='_compute_total', store=True)
    line_ids = fields.One2many('x.line', 'foo_id')

    @api.depends('line_ids.amount', 'tax')
    def _compute_total(self):
        for line in self.line_ids:
            self.total = line.amount
"#;

    #[test]
    fn compute_field_emits_emitted_by_depends_fanout_and_traverse() {
        let graph = extract_from_source(COMPUTE);
        let t = expand(&graph);

        // emitted_by: the field is written by its compute method.
        assert!(has(
            &t,
            "odoo:x_foo.total",
            "emitted_by",
            "odoo:x_foo._compute_total"
        ));

        // depends_on fan-out: one edge per @api.depends arg, subject = the field.
        assert!(has(
            &t,
            "odoo:x_foo.total",
            "depends_on",
            "odoo:x_foo.line_ids.amount"
        ));
        assert!(has(&t, "odoo:x_foo.total", "depends_on", "odoo:x_foo.tax"));

        // The compute body loops over self.line_ids.
        assert!(has(
            &t,
            "odoo:x_foo._compute_total",
            "traverses_relation",
            "odoo:x_foo.line_ids"
        ));

        // One2many relation: target (raw dotted comodel) + inverse_name +
        // cardinality.
        assert!(has(&t, "odoo:x_foo.line_ids", "target", "x.line"));
        assert!(has(&t, "odoo:x_foo.line_ids", "inverse_name", "foo_id"));
        assert!(has(&t, "odoo:x_foo.line_ids", "relation_kind", "one2many"));

        // Codex P2: `line.amount` keeps its relation hop (line ← self.line_ids).
        assert!(has(
            &t,
            "odoo:x_foo._compute_total",
            "reads_field",
            "odoo:x_foo.line_ids.amount"
        ));
        // Codex P2: the store target `self.total = ...` is NOT a read.
        assert!(!has(
            &t,
            "odoo:x_foo._compute_total",
            "reads_field",
            "odoo:x_foo.total"
        ));
    }

    // Reopen scenario: a model split across classes via `_inherit`.
    const REOPEN: &str = r#"
from odoo import models, fields, api


class FooBase(models.Model):
    _name = 'x.foo'
    total = fields.Monetary(compute='_compute_total', store=True)


class FooExt(models.Model):
    _inherit = 'x.foo'

    @api.depends('amount', 'tax')
    def _compute_total(self):
        self.total = self.amount + self.tax
"#;

    #[test]
    fn reopened_model_joins_depends_across_classes() {
        // The computed field is declared in FooBase; its @api.depends method
        // lives in the FooExt reopen. The compute→depends join must run at the
        // model level, after the two classes merge (Codex P2 #3).
        let graph = extract_from_source(REOPEN);
        let t = expand(&graph);
        assert!(has(
            &t,
            "odoo:x_foo.total",
            "emitted_by",
            "odoo:x_foo._compute_total"
        ));
        assert!(has(
            &t,
            "odoo:x_foo.total",
            "depends_on",
            "odoo:x_foo.amount"
        ));
        assert!(has(&t, "odoo:x_foo.total", "depends_on", "odoo:x_foo.tax"));
    }

    #[test]
    fn unparsable_source_yields_empty_graph() {
        let graph = extract_from_source("class Broken(:  # not valid python\n");
        assert!(graph.models.is_empty());
    }

    #[test]
    fn non_model_class_is_skipped() {
        let graph = extract_from_source("class Plain:\n    x = 1\n");
        assert!(graph.models.is_empty());
    }

    // Many2one vs Many2many are byte-identical on (target, inverse_name) —
    // both carry a comodel and no inverse. `relation_kind` is the only
    // signal that separates them, so the OGAR lift can map M2O → BelongsTo
    // and M2M → HasAndBelongsToMany rather than guessing from the `_id`/
    // `_ids` name convention.
    const RELATION_KINDS: &str = r#"
from odoo import models, fields


class ResUsers(models.Model):
    _name = 'res.users'
    partner_id = fields.Many2one('res.partner')
    group_ids = fields.Many2many('res.groups')
    log_ids = fields.One2many('res.users.log', 'user_id')
"#;

    #[test]
    fn relation_kind_separates_many2one_from_many2many() {
        let graph = extract_from_source(RELATION_KINDS);
        let t = expand(&graph);

        // All three carry their comodel as `target`.
        assert!(has(
            &t,
            "odoo:res_users.partner_id",
            "target",
            "res.partner"
        ));
        assert!(has(&t, "odoo:res_users.group_ids", "target", "res.groups"));
        assert!(has(&t, "odoo:res_users.log_ids", "target", "res.users.log"));

        // …but only `relation_kind` tells the cardinality apart.
        assert!(has(
            &t,
            "odoo:res_users.partner_id",
            "relation_kind",
            "many2one"
        ));
        assert!(has(
            &t,
            "odoo:res_users.group_ids",
            "relation_kind",
            "many2many"
        ));
        assert!(has(
            &t,
            "odoo:res_users.log_ids",
            "relation_kind",
            "one2many"
        ));

        // Many2many has no inverse field (its inverse is a join table);
        // only the One2many carries `inverse_name`.
        assert!(!has(
            &t,
            "odoo:res_users.group_ids",
            "inverse_name",
            "user_id"
        ));
        assert!(has(&t, "odoo:res_users.log_ids", "inverse_name", "user_id"));

        // The ndjson round-trips through the closed-vocab parser (relation_kind
        // is now a recognised predicate).
        let nd = to_ndjson(&graph);
        let parsed = ruff_spo_triplet::from_ndjson(&nd).expect("ndjson round-trips");
        assert_eq!(parsed, t);
    }

    #[test]
    fn genuine_inherit_emits_inherits_from_but_reopen_does_not_self_edge() {
        // Two shapes:
        //  (1) a NEW model (`_name` present) that `_inherit`s a DIFFERENT
        //      parent → an is_a edge `sale_order inherits_from mail_thread`.
        //  (2) a bare reopen (`_inherit` only, no `_name`) → `_inherit` IS the
        //      model identity, so it must NOT emit `mail_thread inherits_from
        //      mail_thread` (a self-edge would poison the is_a axis).
        let src = r#"
from odoo import models, fields


class SaleOrder(models.Model):
    _name = 'sale.order'
    _inherit = ['mail.thread', 'sale.order']
    name = fields.Char()


class MailThreadReopen(models.Model):
    _inherit = 'mail.thread'
    extra = fields.Char()
"#;
        let t = expand(&extract_from_source(src));

        // (1) genuine inherit → is_a edge, self-reference filtered out.
        assert!(
            has(&t, "odoo:sale_order", "inherits_from", "odoo:mail_thread"),
            "sale_order should inherit_from mail_thread"
        );
        assert!(
            !has(&t, "odoo:sale_order", "inherits_from", "odoo:sale_order"),
            "self-inherit (`_name` also in `_inherit`) must be filtered"
        );
        // (2) the reopen contributes fields to mail_thread but no self-edge.
        assert!(
            !has(&t, "odoo:mail_thread", "inherits_from", "odoo:mail_thread"),
            "a bare `_inherit` reopen must not self-edge"
        );
        // Provenance: `_inherit` is authoritatively declared → (0.95, 0.90).
        let edge = t
            .iter()
            .find(|x| x.p == "inherits_from" && x.o == "odoo:mail_thread")
            .expect("inherits_from edge present");
        assert!((edge.f - 0.95).abs() < 1e-6 && (edge.c - 0.90).abs() < 1e-6);

        // Byte-compat: still round-trips the closed vocab.
        let parsed = ruff_spo_triplet::from_ndjson(&to_ndjson(&extract_from_source(src))).unwrap();
        assert_eq!(parsed, t);
    }

    // `@api.constrains` / `@api.onchange` fixture: neither decorator computes
    // a field, so their trigger-field-paths land on the `Function` node
    // directly rather than joining through `Field::depends_on`.
    const CONSTRAINS_ONCHANGE: &str = r#"
from odoo import models, fields, api


class Foo(models.Model):
    _name = 'x.foo'
    field_a = fields.Char()
    field_b = fields.Char()
    partner_id = fields.Many2one('res.partner')

    @api.constrains('field_a', 'field_b')
    def _check_x(self):
        pass

    @api.onchange('partner_id')
    def _onchange_partner(self):
        pass
"#;

    #[test]
    fn constrains_decorator_populates_function_constrains() {
        let graph = extract_from_source(CONSTRAINS_ONCHANGE);
        let func = graph.models[0]
            .functions
            .iter()
            .find(|f| f.name == "_check_x")
            .expect("_check_x present");
        assert_eq!(
            func.constrains,
            vec!["field_a".to_string(), "field_b".to_string()]
        );
        assert!(func.onchange.is_empty());
    }

    #[test]
    fn onchange_decorator_populates_function_onchange() {
        let graph = extract_from_source(CONSTRAINS_ONCHANGE);
        let func = graph.models[0]
            .functions
            .iter()
            .find(|f| f.name == "_onchange_partner")
            .expect("_onchange_partner present");
        assert_eq!(func.onchange, vec!["partner_id".to_string()]);
        assert!(func.constrains.is_empty());
    }

    #[test]
    fn depends_arm_unchanged_by_new_decorators() {
        // Regression: the existing compute+depends fixture is completely
        // unaffected by generalising the decorator match to 3 arms.
        let graph = extract_from_source(COMPUTE);
        let t = expand(&graph);
        assert!(has(
            &t,
            "odoo:x_foo.total",
            "depends_on",
            "odoo:x_foo.line_ids.amount"
        ));
        assert!(has(&t, "odoo:x_foo.total", "depends_on", "odoo:x_foo.tax"));

        let compute_fn = graph.models[0]
            .functions
            .iter()
            .find(|f| f.name == "_compute_total")
            .expect("_compute_total present");
        assert!(compute_fn.constrains.is_empty());
        assert!(compute_fn.onchange.is_empty());
    }

    const STORE_KWARG: &str = r#"
from odoo import models, fields


class Foo(models.Model):
    _name = 'x.foo'
    total = fields.Monetary(compute='_compute_total', store=True)
    subtotal = fields.Monetary(compute='_compute_subtotal', store=False)
    tax = fields.Monetary(compute='_compute_tax')
"#;

    #[test]
    fn stored_true_kwarg_captured() {
        let graph = extract_from_source(STORE_KWARG);
        let fields = &graph.models[0].fields;
        let get = |name: &str| fields.iter().find(|f| f.name == name).unwrap();
        assert_eq!(get("total").stored, Some(true));
        assert_eq!(get("subtotal").stored, Some(false));
        assert_eq!(get("tax").stored, None);
    }

    #[test]
    fn ndjson_byte_identical_without_new_facts() {
        // ndjson serialises expanded *triples*, not the IR structs, and
        // `expand` deliberately does not emit the new facts — so no new
        // predicate strings may ever surface in ndjson, with or without
        // `store=` / `@api.constrains` / `@api.onchange` in the source.
        // (The `skip_serializing_if` attributes on the IR fields matter only
        // for direct struct serialisation, which is OGAR-side surface.)
        let graph = extract_from_source(RELATION_KINDS);
        let nd = to_ndjson(&graph);
        assert!(!nd.contains("constrains"));
        assert!(!nd.contains("onchange"));
        assert!(!nd.contains("stored"));
        let parsed = ruff_spo_triplet::from_ndjson(&nd).expect("ndjson round-trips");
        assert_eq!(parsed, expand(&graph));
    }

    // The DTO-arm quartet (writes / guarded_writes / calls) — the coverage
    // table row `.claude/knowledge/fuzzy-recipe-codebook.md` §2 flags as
    // "reads/raises only; needs writes/calls/helpers". Five shapes:
    // (a) a compute writing via a loop var, (b) a blank-guarded default
    // (`if not self.x:`), (c) an or-guarded default (`self.x = self.x or v`),
    // (d) a closed-set ORM-mutator call, (e) a local assignment that must
    // NOT be a write.
    const DTO_ARM: &str = r#"
from odoo import models, fields


class AccountMove(models.Model):
    _name = 'account.move'
    amount_total = fields.Monetary(compute='_compute_amount_total', store=True)
    subtotal = fields.Monetary()
    tax = fields.Monetary()
    name = fields.Char()
    ref = fields.Char()
    line_ids = fields.One2many('account.move.line', 'move_id')

    def _compute_amount_total(self):
        for move in self:
            move.amount_total = move.subtotal + move.tax

    def _set_default_name(self):
        if not self.name:
            self.name = 'draft'

    def _default_ref(self):
        self.ref = self.ref or '/'

    def action_clear_lines(self):
        self.line_ids.unlink()

    def _local_only(self):
        total = 0
        return total
"#;

    const SELF_CALLS: &str = r#"
from odoo import models

class AccountMove(models.Model):
    _name = 'account.move'

    def action_post(self):
        if self:
            self._post(soft=False)
        return False

    def create_entries(self, vals_list):
        with self._check_balanced(vals_list):
            return self.create(vals_list)

    def post_each(self):
        for move in self:
            move._post()
        for line in self.line_ids:
            line._reconcile()

    def chained(self):
        self.filtered(lambda m: m.state == 'draft')._post()
        handler = self._post
        return handler

    def _post(self, soft=True):
        self.write({'state': 'posted'})
"#;

    const SUPER_CALLS: &str = r#"
from odoo import fields, models

class AccountMove(models.Model):
    _inherit = 'account.move'

    def write(self, vals):
        res = super().write(vals)
        super()._check_balanced(vals)
        return super().write(vals) and res

    def unlink(self):
        return super(AccountMove, self).unlink()

    def copy(self, default=None):
        return models.Model.copy(self, default)

    def _post(self, soft=True):
        for move in self:
            models.Model._post(move, soft)
        stamp = fields.Datetime.context_timestamp(self, fields.Datetime.now())
        other = self.env['res.partner']
        other.write.__self__
        return stamp

    def action_dynamic(self):
        parent = super()
        name = getattr(super(), 'action_dynamic')
        inner = lambda: super().action_dynamic()

        def nested(record):
            return super().action_dynamic()

        return parent, name, inner, nested

    @property
    def _sequence_regex(self):
        return self.journal_id.regex or super()._sequence_regex

    def plain(self):
        return self._post()

    def name_get(self):
        return models.Model.name_get(self.env['res.partner'])

    def scoped(self, vals):
        def helper(value=super().scoped(vals)):
            return super(AccountMove, self).scoped(value)

        parent = super(AccountMove, self)
        return helper, parent

    def rebound(self, vals):
        def helper():
            self = None
            return self

        return models.Model.rebound(self, vals)
"#;

    const REBINDING: &str = r#"
from odoo import models

class AccountMove(models.Model):
    _name = 'account.move'

    def loop_over_other_records(self, other_records):
        for record in self:
            record._own_loop()
        for record in other_records:
            record._foreign_loop()
            record.foreign_field = 1

    def plain_reassignment(self, other_record):
        for move in self:
            move._own_before()
            move = other_record
            move._foreign_after()

    def narrowed_in_place(self):
        self = self.sorted(lambda m: m.date)
        self._after_sorted()
        for move in self:
            move.sorted_field = 1

    def derived_recordsets(self):
        todo = self.filtered(lambda m: m.state == 'draft')
        todo.todo_field = 1
        rest = self - todo
        for move in rest:
            move.rest_field = 1
        both = todo | rest
        both._on_union()

    def registry_lookup(self):
        partner = self.env['res.partner'].browse(1)
        partner.registry_field = 1
        partner._registry_call()

    def relation_alias(self):
        lines = self.line_ids.filtered(lambda l: l.balance)
        lines.alias_field = 1
        first = self[0]
        first.first_field = 1

    def mapped_result(self):
        partners = self.mapped('partner_id')
        partners.mapped_field = 1

    def unpacked(self, pairs):
        for record in self:
            record._own_unpacked()
        for record, value in pairs:
            record._foreign_unpacked()

    def union_with_untracked(self, extra):
        moves = self.filtered(lambda m: m.state)
        moves |= extra
        moves._after_untracked_union()

    def post_with_exchange(self):
        to_post = self
        for partial in self.line_ids:
            to_post |= partial.exchange_move_id
        to_post.write({'state': 'posted'})

    def rebound_after_union(self, other):
        to_post = self
        to_post |= other
        to_post = other.browse()
        to_post.write({'foreign': 1})

    def set_ops_on_self(self, other):
        joined = self | other
        joined.left_union = 1
        kept = self
        kept |= other
        kept.left_aug = 1

    def set_ops_on_fields(self, other):
        data = self.data | {'extra': 1}
        data.update({'json_key': 2})
        lines = self.line_ids
        lines |= other
        lines.write({'foreign_line': 1})
"#;

    /// A dict literal passed to `write`/`update` on a tracked recordset writes
    /// each string-literal key; each method pairs a case that must count with
    /// one that must not.
    #[test]
    fn write_dict_literal_keys_are_writes() {
        let graph = extract_from_source(
            r#"
from odoo import models, fields

class AccountMove(models.Model):
    _inherit = 'account.move'

    def post(self, vals):
        self.write({'state': 'posted', 'posted_before': True})
        self.write(vals)

    def each(self, other):
        for move in self:
            move.write({'name': '/'})
        other.write({'foreign': 1})

    def subset(self):
        self.filtered(lambda m: m.state).update({'checked': True})
        self.line_ids.write({'display_type': False})
        self.env['res.partner'].write({'registry': 1})

    def json_dict(self):
        self.update({'own': 1})
        self.data.update({'key': 1})

    def keys(self, key, vals):
        self.write({**vals, 'literal': 1, key: 2})
        self.create({'created': 1})
"#,
        );
        let model = graph
            .models
            .iter()
            .find(|m| m.name == "account_move")
            .expect("account_move model");
        let writes = |name: &str| {
            model
                .functions
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("missing function {name}"))
                .writes
                .clone()
        };
        // Literal keys count; a `vals` argument names no field.
        assert_eq!(writes("post"), ["state", "posted_before"]);
        // A loop variable over `self` is the own recordset; another one is not.
        assert_eq!(writes("each"), ["name"]);
        // A same-model subset writes the field; a relation writes through its
        // prefix; a registry lookup is another model.
        assert_eq!(writes("subset"), ["checked", "line_ids.display_type"]);
        // `update` on the own recordset counts; on an attribute it may be a
        // Json field's dict.
        assert_eq!(writes("json_dict"), ["own"]);
        // Only string-literal keys count, and `create` makes new records.
        assert_eq!(writes("keys"), ["literal"]);
    }

    /// A name keeps its recordset binding only while it denotes that
    /// recordset. Each method below pairs a call or write that must count with
    /// one that must not, under distinct names, so neither half can pass by
    /// accident.
    #[test]
    fn rebinding_a_name_replaces_its_recordset_binding() {
        let graph = extract_from_source(REBINDING);
        let model = graph
            .models
            .iter()
            .find(|m| m.name == "account_move")
            .expect("account_move model");
        let func = |name: &str| {
            model
                .functions
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("missing function {name}"))
        };

        // A later loop over an untracked iterable rebinds the loop variable.
        let f = func("loop_over_other_records");
        assert_eq!(f.self_calls, ["_own_loop"]);
        assert!(!f.writes.contains(&"foreign_field".to_string()));

        // So does a plain assignment; the call before it still counts.
        assert_eq!(func("plain_reassignment").self_calls, ["_own_before"]);

        // Narrowing `self` in place keeps it the own recordset.
        let f = func("narrowed_in_place");
        assert!(f.self_calls.contains(&"_after_sorted".to_string()));
        assert_eq!(f.writes, ["sorted_field"]);

        // Subsets and set operations of the own recordset are the own
        // recordset.
        let f = func("derived_recordsets");
        assert_eq!(f.writes, ["todo_field", "rest_field"]);
        assert!(f.self_calls.contains(&"_on_union".to_string()));

        // A registry lookup returns another model.
        let f = func("registry_lookup");
        assert!(f.writes.is_empty(), "{:?}", f.writes);
        assert!(!f.self_calls.contains(&"_registry_call".to_string()));
        assert!(
            !f.reads.iter().any(|r| r.starts_with("env.")),
            "{:?}",
            f.reads
        );

        // A filtered relation reads through the relation; an element of the
        // own recordset is the own recordset.
        assert_eq!(
            func("relation_alias").writes,
            ["line_ids.alias_field", "first_field"]
        );

        // `mapped` may return another model, so its result is not tracked.
        assert!(func("mapped_result").writes.is_empty());

        // Elements of an unpacked tuple are not tracked.
        assert_eq!(func("unpacked").self_calls, ["_own_unpacked"]);

        // A union keeps the left operand's binding even with an untracked
        // recordset: Odoo raises on mixed models, so the result is of the
        // left operand's model.
        assert!(
            func("union_with_untracked")
                .self_calls
                .contains(&"_after_untracked_union".to_string())
        );
        // `to_post |= partial.exchange_move_id` inside a loop (Odoo's
        // `_post`) keeps `to_post` the own recordset, so the later dict
        // write counts; a plain rebinding afterwards still drops it.
        assert_eq!(func("post_with_exchange").writes, ["state"]);
        assert!(func("rebound_after_union").writes.is_empty());
        // `self | other` and `kept |= other` keep the own recordset in an
        // Odoo model (the plain-class half is
        // `plain::tests::plain_set_operation_keeps_no_binding`); a set
        // operation on a field, which may be a Json dict or another model's
        // recordset, does not.
        assert_eq!(func("set_ops_on_self").writes, ["left_union", "left_aug"]);
        assert!(func("set_ops_on_fields").writes.is_empty());
    }

    #[test]
    fn calls_on_the_own_recordset_are_self_calls() {
        let graph = extract_from_source(SELF_CALLS);
        let model = graph
            .models
            .iter()
            .find(|m| m.name == "account_move")
            .expect("account_move model");
        let func = |name: &str| {
            model
                .functions
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("missing function {name}"))
        };

        // `self._post(soft=False)`: a self call, and not a mutator call.
        let post = func("action_post");
        assert_eq!(post.self_calls, ["_post"]);
        assert!(post.calls.is_empty());
        // The callee is still a load of `self._post`, so `reads` is unchanged.
        assert!(post.reads.contains(&"_post".to_string()));

        // A call in a `with` item is a self call; `self.create(…)` stays a
        // mutator `calls` entry and is not repeated as a self call.
        let create = func("create_entries");
        assert_eq!(create.self_calls, ["_check_balanced"]);
        assert_eq!(create.calls, ["self.create"]);

        // `move` is bound directly over `self`, `line` over `self.line_ids`:
        // only the first call is on the method's own recordset.
        let post_each = func("post_each");
        assert_eq!(post_each.self_calls, ["_post"]);
        assert!(!post_each.self_calls.contains(&"_reconcile".to_string()));

        // A call whose receiver is another call, and a method referenced
        // without calling it, are not self calls; `filtered` itself is.
        assert_eq!(func("chained").self_calls, ["filtered"]);

        // `self.write(…)` is a mutator.
        let inner = func("_post");
        assert!(inner.self_calls.is_empty());
        assert_eq!(inner.calls, ["self.write"]);

        // Self calls are a struct field only: `expand` emits no triple for them.
        let t = expand(&graph);
        assert!(!t.iter().any(|t| t.o.ends_with("_post") && t.p == "calls"));
    }

    #[test]
    fn super_calls_record_each_continuation_with_its_kind() {
        let graph = extract_from_source(SUPER_CALLS);
        let model = graph
            .models
            .iter()
            .find(|m| m.name == "account_move")
            .expect("account_move model");
        let calls = |name: &str| -> Vec<(String, SuperCallKind, String)> {
            model
                .functions
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("missing function {name}"))
                .super_calls
                .iter()
                .map(|c| (c.method.clone(), c.kind, c.class.clone()))
                .collect()
        };
        let call = |m: &str, k, c: &str| (m.to_string(), k, c.to_string());

        // Source order, deduplicated: the second `super().write(vals)` is the
        // same continuation as the first.
        assert_eq!(
            calls("write"),
            [
                call("write", Cooperative, ""),
                call("_check_balanced", OtherMethod, "")
            ]
        );
        assert_eq!(calls("unlink"), [call("unlink", Explicit, "AccountMove")]);
        assert_eq!(
            calls("copy"),
            [call("copy", ParentInvocation, "models.Model")]
        );
        // A loop alias of `self` is the own recordset; a class call of
        // another method with `self` first is a utility call, not recorded.
        assert_eq!(
            calls("_post"),
            [call("_post", ParentInvocation, "models.Model")]
        );
        // A stored `super()`, one passed to `getattr`, and one inside a lambda
        // or a nested function each name no continuation of this method.
        assert_eq!(
            calls("action_dynamic"),
            [call("", Dynamic, ""), call("action_dynamic", Dynamic, ""),]
        );
        // A property read through the parent continues the property.
        assert_eq!(
            calls("_sequence_regex"),
            [call("_sequence_regex", Cooperative, "")]
        );
        assert!(calls("plain").is_empty());
        // A class call of the same method on another recordset is not a
        // continuation of this one.
        assert!(calls("name_get").is_empty());
        // A nested function's default is evaluated in the method, so it is
        // the method's own continuation; its body is not. A `Dynamic`
        // continuation keeps the class it names, in a nested body or stored.
        assert_eq!(
            calls("scoped"),
            [
                call("scoped", Cooperative, ""),
                call("scoped", Dynamic, "AccountMove"),
                call("", Dynamic, "AccountMove"),
            ]
        );
        // `self = None` inside a nested function does not rebind the
        // method's `self`.
        assert_eq!(
            calls("rebound"),
            [call("rebound", ParentInvocation, "models.Model")]
        );

        // `super()` calls are a struct field only: they are not self calls.
        let write = model
            .functions
            .iter()
            .find(|f| f.name == "write")
            .expect("write");
        assert!(write.self_calls.is_empty());
    }

    #[test]
    fn dto_arm_writes_guarded_writes_and_calls() {
        let graph = extract_from_source(DTO_ARM);
        let model = graph
            .models
            .iter()
            .find(|m| m.name == "account_move")
            .expect("account_move model");
        let func = |name: &str| {
            model
                .functions
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("missing function {name}"))
        };

        // (a) `for move in self: move.amount_total = move.subtotal + move.tax`
        // — an unconditional compute write, NOT guarded.
        let compute = func("_compute_amount_total");
        assert_eq!(compute.writes, vec!["amount_total"]);
        assert!(
            compute.guarded_writes.is_empty(),
            "unconditional compute write must not be guarded; got {:?}",
            compute.guarded_writes
        );
        assert!(compute.reads.contains(&"subtotal".to_string()));
        assert!(compute.reads.contains(&"tax".to_string()));

        // (b) `if not self.name: self.name = 'draft'` — the blank-guarded
        // default (J1): guarded_writes is a subset of writes, both "name".
        let default_name = func("_set_default_name");
        assert_eq!(default_name.writes, vec!["name"]);
        assert_eq!(default_name.guarded_writes, vec!["name"]);

        // (c) `self.ref = self.ref or '/'` — the or-guarded default, the
        // Python spelling of ruby's `self.x ||= v`.
        let default_ref = func("_default_ref");
        assert_eq!(default_ref.writes, vec!["ref"]);
        assert_eq!(default_ref.guarded_writes, vec!["ref"]);

        // (d) `self.line_ids.unlink()` — closed-set ORM-mutator dispatch;
        // the receiver renders as the relation path ("line_ids"), not "self".
        let clear_lines = func("action_clear_lines");
        assert_eq!(clear_lines.calls, vec!["line_ids.unlink"]);
        assert!(clear_lines.writes.is_empty());

        // (e) `total = 0` — a bare local assignment must NOT be a write.
        let local_only = func("_local_only");
        assert!(
            local_only.writes.is_empty(),
            "local-var assignment must not be a field write; got {:?}",
            local_only.writes
        );

        // `expand()` emits the quartet as writes_field / writes_if_blank /
        // calls — zero IR change, per the codebook's own acceptance criterion.
        let t = expand(&graph);
        assert!(has(
            &t,
            "odoo:account_move._compute_amount_total",
            "writes_field",
            "odoo:account_move.amount_total"
        ));
        // The unconditional compute write must NOT also carry writes_if_blank.
        assert!(!has(
            &t,
            "odoo:account_move._compute_amount_total",
            "writes_if_blank",
            "odoo:account_move.amount_total"
        ));
        assert!(has(
            &t,
            "odoo:account_move._set_default_name",
            "writes_field",
            "odoo:account_move.name"
        ));
        assert!(has(
            &t,
            "odoo:account_move._set_default_name",
            "writes_if_blank",
            "odoo:account_move.name"
        ));
        assert!(has(
            &t,
            "odoo:account_move._default_ref",
            "writes_field",
            "odoo:account_move.ref"
        ));
        assert!(has(
            &t,
            "odoo:account_move._default_ref",
            "writes_if_blank",
            "odoo:account_move.ref"
        ));
        assert!(has(
            &t,
            "odoo:account_move.action_clear_lines",
            "calls",
            "line_ids.unlink"
        ));

        // The ndjson round-trips through the closed-vocab parser.
        let nd = to_ndjson(&graph);
        let parsed = ruff_spo_triplet::from_ndjson(&nd).expect("ndjson round-trips");
        assert_eq!(parsed, t);
    }
}
