//! Plain-Python arm — the non-Odoo sibling of the top-level `extract*`
//! family.
//!
//! `extract()`/`extract_with()` (see `lib.rs`) gate every class behind
//! `walk::is_model_base` / `_name` / `_inherit` — Odoo markers. A codebase
//! with none of those (the forcing case: `monarch-initiative/dismech`, 586
//! classes / 878 module-level defs / 201 dataclasses, zero Odoo markers)
//! makes `extract()` provably return an empty graph. [`extract_plain`] /
//! [`extract_plain_from_source`] drop the Odoo gate entirely: every
//! module-level `class X:` becomes a [`Model`], no base-class or
//! `_name`/`_inherit` check required.
//!
//! # What it extracts
//!
//! | Plain Python construct                  | IR field           |
//! | ---                                     | ---                |
//! | `class X:` (any bases, any decorators)  | one [`Model`], named `<module>_<X>` |
//! | `class X(Base):`                        | `Base` → [`Model::inherits`] (only `Name`/`Attribute` bases resolve; `Generic[T]`, `metaclass=` keywords, etc. do not) |
//! | `def m(self): ...` in the class body    | [`Function`] via the **same** [`crate::functions::analyze_method`] the Odoo arm uses — it is already language-generic (it only ever looks at `self`, `for`/`if`/`raise`/`Assign` statements, and a closed ORM-mutator-name list; none of that is Odoo-specific) |
//! | `def helper(): ...` at module level      | attached to a synthetic per-module [`Model`] named `<module>` (only emitted when the module has at least one top-level def) |
//! | `x: T` / `x: T = ...` (`AnnAssign`)     | a [`Field`] is ALWAYS recorded; `field_type` is the annotation's simple name (a bare `Name`, or the head of a `Subscript` — `list[str]` → `"list"`) lowercased, or `None` for a more complex annotation (union types, etc. — never guessed) |
//! | `x = <literal>` (bare `Assign`)          | a [`Field`] is recorded ONLY when the literal kind is trivially inferable (str/int/float/bool/list/dict/set/tuple); anything else (a call, a name, a binop, …) is skipped entirely — no field is invented for an assignment whose type can't be read off the RHS |
//!
//! Model names are normalised the same way the Odoo arm normalises
//! `account.move` → `account_move`: the module's dotted path (`export.
//! sepio_export`, computed from the file's path relative to the extraction
//! root) has its dots replaced with underscores before being joined to the
//! class name with `_`.
//!
//! No new [`ruff_spo_triplet::Predicate`] variants are introduced — the enum
//! is closed. Everything here reuses the existing core-7 predicate surface
//! (`rdf:type`, `has_function`, `has_field`, `field_type`, `reads_field`,
//! `writes_field`, `writes_if_blank`, `raises`, `traverses_relation`,
//! `calls`, `inherits_from`) via [`crate::to_ndjson`] / `ruff_spo_triplet::expand`
//! unchanged.

use std::fs;
use std::path::Path;

use ruff_python_ast::{Expr, Number, Operator, Stmt, StmtAssign, StmtClassDef};
use ruff_python_parser::parse_module;
use ruff_spo_triplet::{Field, Function, Model, ModelGraph};

use crate::functions::{Frontend, analyze_method};
use crate::name_id;

/// Why one site contributed less than it could have — the plain arm's
/// residual ledger, mirroring the intake-arm slag doctrine: every silent
/// skip becomes a **named, addressed** row, and there is deliberately no
/// catch-all variant (`Other`/`Opaque` would hide exactly the information
/// the ledger exists to surface). Each variant names a gap the module doc
/// already declares; the ledger makes the gap *measurable* so a residual
/// histogram over a real corpus can say where a drill-down would pay off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PlainResidualReason {
    /// The file failed to parse; the whole module contributed nothing.
    UnparsableSource,
    /// A module-level single-name constant (`Assign`/`AnnAssign`) — the
    /// harvest does not walk module-level assignments, so the constant is
    /// invisible.
    ModuleConstant,
    /// A string-literal constant whose value is CURIE-shaped
    /// (`PREFIX:localid`). The **prefix is the only drillable segment** —
    /// OBO locals and SNOMED sctids alike are opaque, and hierarchy for
    /// such vocabularies lives in the ontology's *edges*, not in the
    /// identifier string — so `detail` carries the prefix verbatim and the
    /// local id is never parsed. At module level the whole constant is
    /// invisible (this subsumes [`Self::ModuleConstant`] — one row, not
    /// two); at class level the `Field` IS emitted (as `str`) but the
    /// VALUE channel is unharvested, which is what this row records.
    CurieConstant,
    /// A `class` nested inside a class body — not walked (same posture as
    /// the Odoo arm).
    NestedClass,
    /// An `AnnAssign` field that WAS emitted but whose annotation could
    /// not be reduced to a simple head (`field_type` is `None`): union
    /// types, forward-reference strings, … `detail` is the annotation
    /// expression's kind tag.
    UnresolvedAnnotation,
    /// A class-level single-name `Assign` whose RHS is not a trivially
    /// inferable literal — no field emitted. `detail` is the RHS kind tag.
    NonLiteralAssign,
    /// An `Assign`/`AnnAssign` whose target is not a single plain name
    /// (tuple / chained / attribute targets) — nothing emitted.
    NonNameAssignTarget,
    /// A base-class expression that did not resolve to a terminal name
    /// (`Generic[T]`, a call, …) — the inherits edge is dropped. `detail`
    /// is the base expression's kind tag.
    UnresolvedBase,
    /// A Django relation field (`ForeignKey` / `ManyToManyField` /
    /// `OneToOneField`) whose related model is neither a name, a string
    /// literal nor a dotted name (`to=` built by a call, …). The [`Field`]
    /// is emitted with its `relation_kind` but without a `target`. `detail`
    /// is the expression's kind tag. Only produced with
    /// [`PlainDrillConfig::django_model_fields`] on.
    UnresolvedRelationTarget,
}

impl PlainResidualReason {
    /// Stable `snake_case` tag for histograms and TSV output.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnparsableSource => "unparsable_source",
            Self::ModuleConstant => "module_constant",
            Self::CurieConstant => "curie_constant",
            Self::NestedClass => "nested_class",
            Self::UnresolvedAnnotation => "unresolved_annotation",
            Self::NonLiteralAssign => "non_literal_assign",
            Self::NonNameAssignTarget => "non_name_assign_target",
            Self::UnresolvedBase => "unresolved_base",
            Self::UnresolvedRelationTarget => "unresolved_relation_target",
        }
    }
}

/// One addressed residual row: which module, which class (if any), which
/// name (if the site has one), and a reason-specific `detail` (a CURIE
/// prefix, an expression kind tag). "Addressed" is the point — a residual
/// a proposer cannot locate is noise, not ore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainResidual {
    pub reason: PlainResidualReason,
    /// Dotted module path (`export.sepio_export`).
    pub module: String,
    /// Enclosing class name, or `None` at module level.
    pub context: Option<String>,
    /// The assigned/base/class name at the site, when it has one.
    pub name: Option<String>,
    /// Reason-specific payload — see [`PlainResidualReason`].
    pub detail: Option<String>,
}

/// Config the plain arm consults before falling back to its default
/// (residual-producing) behaviour. **Additive-only**: with
/// [`PlainDrillConfig::default()`], every extraction entry point is
/// byte-identical to the config-free path — pinned by
/// `config_off_matches_default_extraction`.
///
/// This is the promotion gate `drill.rs`'s module doc said this arc did
/// not yet build. One rule is wired end-to-end here, deliberately not
/// all four residual reasons at once: `unwrap_optional_annotation`,
/// chosen because it measured CROSS-CORPUS (dismech 96, ruff/scripts 12,
/// genuinely absent — not merely below threshold — on the A2UI SDK),
/// unlike the `LinkML` `call:PermissibleValue`/`call:EnumDefinition`
/// factories from `crate::drill`'s measurement, which are corpus-scoped
/// to dismech and would need a per-corpus config row, not a generic one.
/// More rules join this struct as siblings; none are ever removed —
/// RESERVE, DON'T RECLAIM, the same discipline the V3 config trie uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlainDrillConfig {
    /// Resolve a `T | None` / `None | T` annotation to `T`'s own
    /// `field_type_from_annotation` reading instead of leaving it
    /// [`PlainResidualReason::UnresolvedAnnotation`]. Any other `BinOp`
    /// shape (`int & str`, an arithmetic annotation, …) is untouched —
    /// this rule recognises exactly one shape, never guesses.
    pub unwrap_optional_annotation: bool,
    /// Read a class-level `name = models.<Kind>(...)` (a Django model
    /// field) as a [`Field`] instead of a
    /// [`PlainResidualReason::NonLiteralAssign`] row. Only a call whose
    /// receiver is the bare name `models` and whose constructor is
    /// `ForeignKey` or ends in `Field` qualifies; `models.Manager()`,
    /// `models.Index(...)` and a bare `CharField(...)` imported by name stay
    /// residuals. Off by default because `models.X(...)` is a Django
    /// convention, not a Python one: another codebase may have its own
    /// `models` module. See [`django_field`] for the mapping.
    pub django_model_fields: bool,
}

/// The non-`None` operand of a `BinOp(BitOr)` when exactly one side is a
/// bare `None` literal — `T | None` or `None | T`. `None` for any other
/// shape (`int | str`, `T | U | None`'s outer node, …): a chained union
/// is a nested `BinOp` on one side, which this function does not descend
/// into, so `T | U | None` stays unresolved rather than guessing which
/// arm to keep.
fn optional_operand<'a>(left: &'a Expr, right: &'a Expr) -> Option<&'a Expr> {
    match (left, right) {
        (Expr::NoneLiteral(_), other) => Some(other),
        (other, Expr::NoneLiteral(_)) => Some(other),
        _ => None,
    }
}

/// The IRI namespace prefix [`extract_plain_from_source`] stamps on the
/// [`ModelGraph`] it returns before [`extract_plain`] overwrites it with the
/// caller-supplied namespace.
const PLAIN_NAMESPACE: &str = "py";

/// Extract a [`ModelGraph`] from a single Python source string, treating
/// `module` as its dotted module path (e.g. `"export.sepio_export"` for
/// `export/sepio_export.py`). Every top-level `class`/`def` becomes a
/// [`Model`]/[`Function`] — see the module doc for the exact mapping.
///
/// A source that fails to parse contributes nothing (returns an empty
/// graph), mirroring the Odoo extractor's silent-skip invariant.
#[must_use]
pub fn extract_plain_from_source(source: &str, module: &str) -> ModelGraph {
    extract_plain_from_source_with_residuals(source, module).0
}

/// [`extract_plain_from_source`], additionally returning the residual
/// ledger — one [`PlainResidual`] row per site that contributed less than
/// it could have. The graph half is identical to what
/// [`extract_plain_from_source`] returns; the ledger is strictly additive
/// observation, never a behaviour change.
#[must_use]
pub fn extract_plain_from_source_with_residuals(
    source: &str,
    module: &str,
) -> (ModelGraph, Vec<PlainResidual>) {
    extract_plain_from_source_with_config(source, module, PlainDrillConfig::default())
}

/// [`extract_plain_from_source_with_residuals`], additionally taking a
/// [`PlainDrillConfig`]. With the default config this is byte-identical
/// to the config-free path — see [`PlainDrillConfig`]'s doc for why that
/// equivalence is pinned rather than assumed.
#[must_use]
pub fn extract_plain_from_source_with_config(
    source: &str,
    module: &str,
    config: PlainDrillConfig,
) -> (ModelGraph, Vec<PlainResidual>) {
    let module_prefix = module.replace('.', "_");
    let mut residuals = Vec::new();
    let Ok(parsed) = parse_module(source) else {
        residuals.push(PlainResidual {
            reason: PlainResidualReason::UnparsableSource,
            module: module.to_string(),
            context: None,
            name: None,
            detail: None,
        });
        return (ModelGraph::new(PLAIN_NAMESPACE), residuals);
    };

    let mut models = Vec::new();
    let mut module_functions = Vec::new();
    for stmt in &parsed.syntax().body {
        match stmt {
            Stmt::ClassDef(class) => {
                models.push(walk_plain_class(
                    class,
                    &module_prefix,
                    module,
                    config,
                    &mut residuals,
                ));
            }
            Stmt::FunctionDef(func) => module_functions.push(analyze_method(func, Frontend::Plain)),
            Stmt::Assign(assign) => {
                record_module_constant(
                    single_name_target(assign),
                    Some(&assign.value),
                    module,
                    &mut residuals,
                );
            }
            Stmt::AnnAssign(ann) => {
                record_module_constant(
                    name_id(&ann.target),
                    ann.value.as_deref(),
                    module,
                    &mut residuals,
                );
            }
            _ => {}
        }
    }
    if !module_functions.is_empty() {
        models.push(Model {
            name: module_prefix,
            functions: module_functions
                .into_iter()
                .map(function_from_raw)
                .collect(),
            ..Model::default()
        });
    }

    (
        ModelGraph {
            namespace: PLAIN_NAMESPACE.to_string(),
            models,
        },
        residuals,
    )
}

/// Extract a [`ModelGraph`] from a source tree (recursively reads `*.py`),
/// under the given `namespace`. Module names are derived from each file's
/// path relative to `root` (`graph.py` → `"graph"`, `export/sepio_export.py`
/// → `"export.sepio_export"`); a file whose path isn't valid UTF-8 is
/// skipped (same silent-skip posture as an unparsable file).
#[must_use]
pub fn extract_plain(root: &Path, namespace: &str) -> ModelGraph {
    extract_plain_with_residuals(root, namespace).0
}

/// [`extract_plain`], additionally returning the residual ledger
/// accumulated across every file in the tree.
#[must_use]
pub fn extract_plain_with_residuals(
    root: &Path,
    namespace: &str,
) -> (ModelGraph, Vec<PlainResidual>) {
    extract_plain_tree_with_config(root, namespace, PlainDrillConfig::default())
}

/// [`extract_plain_with_residuals`], additionally taking a
/// [`PlainDrillConfig`] — the tree-level counterpart of
/// [`extract_plain_from_source_with_config`].
#[must_use]
pub fn extract_plain_tree_with_config(
    root: &Path,
    namespace: &str,
    config: PlainDrillConfig,
) -> (ModelGraph, Vec<PlainResidual>) {
    let mut models = Vec::new();
    let mut residuals = Vec::new();
    collect_plain(root, root, config, &mut models, &mut residuals);
    (
        ModelGraph {
            namespace: namespace.to_string(),
            models,
        },
        residuals,
    )
}

/// Recursively collect every `*.py` file's models under `dir`.
fn collect_plain(
    root: &Path,
    dir: &Path,
    config: PlainDrillConfig,
    out: &mut Vec<Model>,
    residuals: &mut Vec<PlainResidual>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_plain(root, &path, config, out, residuals);
        } else if path.extension().is_some_and(|e| e == "py")
            && let Ok(src) = fs::read_to_string(&path)
            && let Some(module) = module_name(root, &path)
        {
            let (graph, mut rows) = extract_plain_from_source_with_config(&src, &module, config);
            out.extend(graph.models);
            residuals.append(&mut rows);
        }
    }
}

/// Record a module-level single-name constant on the residual ledger:
/// [`PlainResidualReason::CurieConstant`] when its value is a CURIE-shaped
/// string literal (with the prefix as `detail` — subsuming the plain
/// module-constant row so one site never produces two rows), otherwise
/// [`PlainResidualReason::ModuleConstant`]; a non-single-name target is a
/// [`PlainResidualReason::NonNameAssignTarget`] row instead.
fn record_module_constant(
    target: Option<&str>,
    value: Option<&Expr>,
    module: &str,
    residuals: &mut Vec<PlainResidual>,
) {
    let Some(name) = target else {
        residuals.push(PlainResidual {
            reason: PlainResidualReason::NonNameAssignTarget,
            module: module.to_string(),
            context: None,
            name: None,
            detail: None,
        });
        return;
    };
    let curie = value.and_then(curie_prefix_of_literal);
    residuals.push(PlainResidual {
        reason: if curie.is_some() {
            PlainResidualReason::CurieConstant
        } else {
            PlainResidualReason::ModuleConstant
        },
        module: module.to_string(),
        context: None,
        name: Some(name.to_string()),
        detail: curie,
    });
}

/// The CURIE prefix of a string-literal expression whose value looks like
/// `PREFIX:localid`, or `None`. Deliberately prefix-only: OBO locals and
/// SNOMED sctids are opaque, and hierarchy for such vocabularies lives in
/// the ontology's edges — the local id is never parsed here. The shape
/// check rejects URLs (`https://…` — rest starts with `/`), Windows paths
/// (backslash in rest), clock times (`12:30` — prefix must start
/// alphabetic), and anything containing whitespace.
fn curie_prefix_of_literal(value: &Expr) -> Option<String> {
    let Expr::StringLiteral(lit) = value else {
        return None;
    };
    let s = lit.value.to_str();
    let (prefix, rest) = s.split_once(':')?;
    let prefix_ok = !prefix.is_empty()
        && prefix.len() <= 32
        && prefix
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        && prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    let rest_ok = !rest.is_empty()
        && !rest
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '\\'));
    (prefix_ok && rest_ok).then(|| prefix.to_string())
}

/// The detail for a [`PlainResidualReason::NonLiteralAssign`] row: for a
/// call expression whose callee resolves to a terminal name, `"call:<name>"`
/// (`field(default_factory=list)` -> `"call:field"`, `a.b.factory()` ->
/// `"call:factory"`) so the drill signal can distinguish which factory
/// functions dominate a corpus's non-literal assigns instead of lumping
/// every call under one bucket; anything else falls back to
/// [`expr_kind`] unchanged (a call whose own callee is itself a call,
/// subscript, etc. stays the generic `"call"` — never guessed).
fn non_literal_assign_detail(expr: &Expr) -> String {
    if let Expr::Call(call) = expr
        && let Some(callee) = base_name(&call.func)
    {
        format!("call:{callee}")
    } else {
        expr_kind(expr).to_string()
    }
}

/// Compact kind tag for an expression, used as residual `detail`. The
/// closed reason taxonomy lives in [`PlainResidualReason`]; this tag is
/// free-text granularity underneath it, so the trailing arm is acceptable
/// here (it coarsens detail, never lumps reasons).
fn expr_kind(expr: &Expr) -> &'static str {
    match expr {
        Expr::Name(_) => "name",
        Expr::Attribute(_) => "attribute",
        Expr::Call(_) => "call",
        Expr::BinOp(_) => "binop",
        Expr::Subscript(_) => "subscript",
        Expr::StringLiteral(_) => "stringliteral",
        Expr::FString(_) => "fstring",
        Expr::Tuple(_) => "tuple",
        Expr::List(_) => "list",
        Expr::Dict(_) => "dict",
        Expr::Set(_) => "set",
        Expr::Lambda(_) => "lambda",
        Expr::If(_) => "ifexp",
        Expr::UnaryOp(_) => "unaryop",
        Expr::Compare(_) => "compare",
        Expr::Starred(_) => "starred",
        Expr::Named(_) => "named",
        Expr::Await(_) => "await",
        _ => "other_expr",
    }
}

/// The dotted module name for `file`, relative to `root`: strip the `.py`
/// extension, then join the remaining path components with `.`.
fn module_name(root: &Path, file: &Path) -> Option<String> {
    let rel = file.strip_prefix(root).ok()?.with_extension("");
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    (!parts.is_empty()).then(|| parts.join("."))
}

/// Walk one top-level `class X(Base1, Base2):` into a [`Model`], recording
/// every under-contributing site on the residual ledger.
fn walk_plain_class(
    class: &StmtClassDef,
    module_prefix: &str,
    module: &str,
    config: PlainDrillConfig,
    residuals: &mut Vec<PlainResidual>,
) -> Model {
    let class_name = class.name.id.to_string();
    let residual = |reason, name: Option<String>, detail: Option<String>| PlainResidual {
        reason,
        module: module.to_string(),
        context: Some(class_name.clone()),
        name,
        detail,
    };
    let mut fields = Vec::new();
    let mut functions = Vec::new();
    for stmt in &class.body {
        match stmt {
            Stmt::AnnAssign(ann) => {
                if let Some(name) = name_id(&ann.target) {
                    let field_type = field_type_from_annotation(&ann.annotation, config);
                    if field_type.is_none() {
                        residuals.push(residual(
                            PlainResidualReason::UnresolvedAnnotation,
                            Some(name.to_string()),
                            Some(expr_kind(&ann.annotation).to_string()),
                        ));
                    }
                    fields.push(Field {
                        name: name.to_string(),
                        field_type,
                        ..Field::default()
                    });
                } else {
                    residuals.push(residual(
                        PlainResidualReason::NonNameAssignTarget,
                        None,
                        None,
                    ));
                }
            }
            Stmt::Assign(assign) => {
                if let Some(name) = single_name_target(assign) {
                    if let Some(field_type) = field_type_from_literal(&assign.value) {
                        // The field IS emitted; a CURIE-shaped value still
                        // gets a row because the VALUE channel is dropped.
                        if let Some(prefix) = curie_prefix_of_literal(&assign.value) {
                            residuals.push(residual(
                                PlainResidualReason::CurieConstant,
                                Some(name.to_string()),
                                Some(prefix),
                            ));
                        }
                        fields.push(Field {
                            name: name.to_string(),
                            field_type: Some(field_type),
                            ..Field::default()
                        });
                    } else if config.django_model_fields
                        && let Some((field, unresolved)) =
                            django_field(name, &assign.value, &class_name)
                    {
                        if let Some(kind) = unresolved {
                            residuals.push(residual(
                                PlainResidualReason::UnresolvedRelationTarget,
                                Some(name.to_string()),
                                Some(kind.to_string()),
                            ));
                        }
                        fields.push(field);
                    } else {
                        residuals.push(residual(
                            PlainResidualReason::NonLiteralAssign,
                            Some(name.to_string()),
                            Some(non_literal_assign_detail(&assign.value)),
                        ));
                    }
                } else {
                    residuals.push(residual(
                        PlainResidualReason::NonNameAssignTarget,
                        None,
                        None,
                    ));
                }
            }
            Stmt::FunctionDef(func) => {
                functions.push(function_from_raw(analyze_method(func, Frontend::Plain)));
            }
            Stmt::ClassDef(nested) => {
                residuals.push(residual(
                    PlainResidualReason::NestedClass,
                    Some(nested.name.id.to_string()),
                    None,
                ));
            }
            _ => {}
        }
    }

    let mut inherits = Vec::new();
    if let Some(args) = class.arguments.as_deref() {
        for base in &args.args {
            match base_name(base) {
                Some(name) => inherits.push(name),
                None => residuals.push(residual(
                    PlainResidualReason::UnresolvedBase,
                    None,
                    Some(expr_kind(base).to_string()),
                )),
            }
        }
    }

    Model {
        name: format!("{module_prefix}_{}", class.name.id),
        fields,
        functions,
        inherits,
        ..Model::default()
    }
}

/// Read `name = models.<Kind>(...)` as a Django model field.
///
/// Returns `None` unless the call's receiver is the bare name `models` and
/// `<Kind>` is `ForeignKey` or ends in `Field`. Otherwise returns the
/// [`Field`] together with the kind tag of a relation target that could not
/// be read (for an [`PlainResidualReason::UnresolvedRelationTarget`] row).
///
/// | Django | `Field` |
/// | --- | --- |
/// | `ForeignKey` | `relation_kind = "many2one"` |
/// | `ManyToManyField` | `relation_kind = "many2many"` |
/// | `OneToOneField` | `relation_kind = "one2one"` |
/// | any other `<X>Field` | `field_type = "<x>"`: the constructor lowercased with the `Field` suffix removed (`CharField` → `char`, `DateTimeField` → `datetime`), the same vocabulary the Odoo arm emits |
/// | first positional or `to=` | `target`: a name or dotted name verbatim, a string literal verbatim; `"self"` resolves to the enclosing class, which is what Django defines it to mean |
/// | `null=` | `not_null`: Django columns are `NOT NULL` unless `null=True`, so an absent `null=` or `null=False` gives `Some(true)`, `null=True` gives `None`, and a non-literal `null=` gives `None`. A `ManyToManyField` has no column and never sets it |
///
/// The relation vocabulary is Odoo's (`many2one`, `many2many`) because the
/// cardinality is the same and downstream lifts already read it. Odoo has no
/// one-to-one field, so `one2one` is new. `related_name=` is not read: it
/// names the reverse accessor on the target, which is not what
/// [`Field::inverse_name`] holds (the forward field a One2many points back
/// through).
fn django_field(
    name: &str,
    value: &Expr,
    class_name: &str,
) -> Option<(Field, Option<&'static str>)> {
    let Expr::Call(call) = value else {
        return None;
    };
    let Expr::Attribute(func) = &*call.func else {
        return None;
    };
    if name_id(&func.value) != Some("models") {
        return None;
    }
    let kind = func.attr.id.as_str();
    let relation_kind = match kind {
        "ForeignKey" => Some("many2one"),
        "ManyToManyField" => Some("many2many"),
        "OneToOneField" => Some("one2one"),
        _ if kind.ends_with("Field") && kind.len() > "Field".len() => None,
        _ => return None,
    };
    let args = &call.arguments;
    let mut unresolved = None;
    let target = if relation_kind.is_some() {
        let expr = args
            .find_keyword("to")
            .map(|kw| &kw.value)
            .or_else(|| args.find_positional(0));
        let read = expr.and_then(|e| match e {
            Expr::StringLiteral(s) if s.value.to_str() == "self" => Some(class_name.to_string()),
            Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
            other => dotted_name(other),
        });
        if read.is_none() {
            unresolved = Some(expr.map_or("missing", expr_kind));
        }
        read
    } else {
        None
    };
    let field_type = relation_kind
        .is_none()
        .then(|| kind.trim_end_matches("Field").to_lowercase());
    let not_null = if relation_kind == Some("many2many") {
        None
    } else {
        match args.find_keyword("null") {
            None => Some(true),
            Some(kw) => match &kw.value {
                Expr::BooleanLiteral(b) if !b.value => Some(true),
                _ => None,
            },
        }
    };
    Some((
        Field {
            name: name.to_string(),
            target,
            relation_kind: relation_kind.map(str::to_string),
            field_type,
            not_null,
            ..Field::default()
        },
        unresolved,
    ))
}

/// `a.b.C` → `"a.b.C"`, `C` → `"C"`; `None` for anything that is not a
/// chain of attribute accesses ending in a name.
fn dotted_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Name(n) => Some(n.id.to_string()),
        Expr::Attribute(a) => dotted_name(&a.value).map(|head| format!("{head}.{}", a.attr.id)),
        _ => None,
    }
}

/// The single LHS identifier of `x = ...`, or `None` for tuple/chained
/// (`a = b = ...`) targets. Local copy of `walk::single_name_target` — that
/// one is private to its module and this arm has no Odoo-specific coupling
/// to reuse it through.
fn single_name_target(assign: &StmtAssign) -> Option<&str> {
    match assign.targets.as_slice() {
        [target] => name_id(target),
        _ => None,
    }
}

/// A base-class expression's terminal name: `Base` for `class X(Base):`,
/// `Enum` for `class X(enum.Enum):`. `None` for anything else
/// (`Generic[T]`, a call expression, …) — never guessed.
fn base_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Name(n) => Some(n.id.to_string()),
        Expr::Attribute(a) => Some(a.attr.id.to_string()),
        _ => None,
    }
}

/// The lowercased simple name of an `AnnAssign` annotation: a bare `Name`
/// (`int`, `str`), an `Attribute`'s terminal name (`dataclasses.KW_ONLY` →
/// `"kw_only"`), or a `Subscript`'s head (`list[str]` → `"list"`,
/// `typing.Optional[int]` → `"optional"`). `None` for anything more complex
/// (union types `str | None`, `Callable[[int], str]`'s parameter list, …).
fn field_type_from_annotation(annotation: &Expr, config: PlainDrillConfig) -> Option<String> {
    if config.unwrap_optional_annotation
        && let Expr::BinOp(binop) = annotation
        && binop.op == Operator::BitOr
        && let Some(inner) = optional_operand(&binop.left, &binop.right)
    {
        return field_type_from_annotation(inner, config);
    }
    let head = match annotation {
        Expr::Name(n) => n.id.as_str(),
        Expr::Attribute(a) => a.attr.id.as_str(),
        Expr::Subscript(sub) => match &*sub.value {
            Expr::Name(n) => n.id.as_str(),
            Expr::Attribute(a) => a.attr.id.as_str(),
            _ => return None,
        },
        _ => return None,
    };
    Some(head.to_lowercase())
}

/// The trivially-inferable literal kind of a bare `x = <value>` RHS, or
/// `None` when the RHS isn't a literal (a call, a name, a binop, …) — in
/// which case [`walk_plain_class`] skips the field entirely rather than
/// guessing.
fn field_type_from_literal(value: &Expr) -> Option<String> {
    match value {
        Expr::StringLiteral(_) => Some("str".to_string()),
        Expr::BooleanLiteral(_) => Some("bool".to_string()),
        Expr::NumberLiteral(n) => Some(
            match n.value {
                Number::Int(_) => "int",
                Number::Float(_) => "float",
                Number::Complex { .. } => "complex",
            }
            .to_string(),
        ),
        Expr::List(_) => Some("list".to_string()),
        Expr::Dict(_) => Some("dict".to_string()),
        Expr::Set(_) => Some("set".to_string()),
        Expr::Tuple(_) => Some("tuple".to_string()),
        _ => None,
    }
}

/// Lift a `crate::RawMethod` into the frontend-agnostic [`Function`] IR —
/// the same field-for-field mapping `lib.rs::build_graph` uses for the Odoo
/// arm (this arm has no compute→depends join, so every field maps directly).
fn function_from_raw(m: crate::RawMethod) -> Function {
    Function {
        name: m.name,
        reads: m.reads,
        raises: m.raises,
        traverses: m.traverses,
        writes: m.writes,
        guarded_writes: m.guarded_writes,
        calls: m.calls,
        constrains: m.constrains,
        onchange: m.onchange,
        super_calls: m.super_calls,
        // Ruby-arm facts, no Python analogue.
        self_calls: Vec::new(),
        receiver_reads: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruff_spo_triplet::expand;

    fn model<'a>(graph: &'a ModelGraph, name: &str) -> &'a Model {
        graph
            .models
            .iter()
            .find(|m| m.name == name)
            .unwrap_or_else(|| panic!("missing model {name}"))
    }

    // A dataclass with annotated fields — no Odoo markers at all.
    const DATACLASS: &str = r#"
from dataclasses import dataclass


@dataclass
class Point:
    x: int
    y: int = 0
    label: str = "origin"
"#;

    #[test]
    fn dataclass_annotated_fields_become_typed_fields() {
        let graph = extract_plain_from_source(DATACLASS, "mod");
        assert_eq!(graph.models.len(), 1);
        let m = model(&graph, "mod_Point");
        assert_eq!(m.fields.len(), 3);
        let get = |name: &str| m.fields.iter().find(|f| f.name == name).unwrap();
        assert_eq!(get("x").field_type.as_deref(), Some("int"));
        assert_eq!(get("y").field_type.as_deref(), Some("int"));
        assert_eq!(get("label").field_type.as_deref(), Some("str"));
        assert!(m.inherits.is_empty());
        assert!(m.functions.is_empty());

        // The core-7 predicates still expand unchanged — no new predicate
        // strings, no Odoo namespace leaking into a plain-Python namespace.
        let graph_ns = ModelGraph {
            namespace: "py".to_string(),
            ..graph
        };
        let t = expand(&graph_ns);
        assert!(
            t.iter().any(|tr| tr.s == "py:mod_Point"
                && tr.p == "rdf:type"
                && tr.o == "ogit:ObjectType")
        );
        assert!(
            t.iter()
                .any(|tr| tr.s == "py:mod_Point.x" && tr.p == "field_type" && tr.o == "int")
        );
    }

    // A plain (non-dataclass) class with a base and a method exercising
    // reads / writes / raises / calls.
    const PLAIN_WITH_BASE: &str = r#"
class Thing(Base):
    def process(self):
        if self.value:
            self.data = self.value
        self.data.update({"a": 1})
        raise ValueError("bad")
"#;

    #[test]
    fn plain_class_with_base_and_method_facts() {
        let graph = extract_plain_from_source(PLAIN_WITH_BASE, "mod");
        assert_eq!(graph.models.len(), 1);
        let m = model(&graph, "mod_Thing");
        assert_eq!(m.inherits, vec!["Base".to_string()]);
        assert_eq!(m.functions.len(), 1);
        let f = &m.functions[0];
        assert_eq!(f.name, "process");
        assert!(f.reads.contains(&"value".to_string()));
        assert_eq!(f.writes, vec!["data".to_string()]);
        assert_eq!(f.raises, vec!["ValueError".to_string()]);
        assert_eq!(f.calls, vec!["data.update".to_string()]);
    }

    /// In a plain class `self | other` may return anything, so neither a set
    /// operation nor an augmented one keeps `self`'s binding when the other
    /// operand is untracked; the Odoo half is in
    /// `tests::rebinding_a_name_replaces_its_recordset_binding`.
    #[test]
    fn plain_set_operation_keeps_no_binding() {
        let graph = extract_plain_from_source(
            "class Thing:\n    def set_ops_on_self(self, other):\n        joined = self | other\n        joined.left_union = 1\n        kept = self\n        kept |= other\n        kept.left_aug = 1\n        same = self\n        same |= self\n        same.both_sides = 1\n",
            "mod",
        );
        let f = &model(&graph, "mod_Thing").functions[0];
        assert_eq!(f.writes, ["both_sides"]);
    }

    #[test]
    fn plain_class_keeps_its_super_calls() {
        let graph = extract_plain_from_source(
            "class Child(Parent):\n    def write(self, vals):\n        return super().write(vals)\n",
            "mod",
        );
        let f = &model(&graph, "mod_Child").functions[0];
        assert_eq!(
            f.super_calls,
            [ruff_spo_triplet::SuperCall {
                method: "write".to_string(),
                kind: ruff_spo_triplet::SuperCallKind::Cooperative,
                class: String::new(),
            }]
        );
    }

    // A module-level def with no enclosing class.
    const MODULE_LEVEL_DEF: &str = r#"
def helper(x):
    return x + 1
"#;

    #[test]
    fn module_level_def_attaches_to_synthetic_module_model() {
        let graph = extract_plain_from_source(MODULE_LEVEL_DEF, "mod");
        assert_eq!(graph.models.len(), 1);
        let m = model(&graph, "mod");
        assert_eq!(m.functions.len(), 1);
        assert_eq!(m.functions[0].name, "helper");
        assert!(m.fields.is_empty());
    }

    #[test]
    fn module_with_no_classes_or_defs_yields_empty_graph() {
        let graph = extract_plain_from_source("x = 1\n", "mod");
        assert!(graph.models.is_empty());
    }

    #[test]
    fn unparsable_source_yields_empty_graph() {
        let graph = extract_plain_from_source("class Broken(:  # not valid python\n", "mod");
        assert!(graph.models.is_empty());
    }

    #[test]
    fn bare_literal_assignment_only_recorded_when_trivially_inferable() {
        let src = r#"
class Config:
    DEBUG = True
    NAME = "x"
    COUNT = 3
    RATIO = 1.5
    TAGS = ["a"]
    OPTS = {"a": 1}
    UNIQUE = {1, 2}
    PAIR = (1, 2)
    computed = some_call()
    aliased = OtherClass
"#;
        let graph = extract_plain_from_source(src, "mod");
        let m = model(&graph, "mod_Config");
        assert_eq!(m.fields.len(), 8);
        let get = |name: &str| m.fields.iter().find(|f| f.name == name).unwrap();
        assert_eq!(get("DEBUG").field_type.as_deref(), Some("bool"));
        assert_eq!(get("NAME").field_type.as_deref(), Some("str"));
        assert_eq!(get("COUNT").field_type.as_deref(), Some("int"));
        assert_eq!(get("RATIO").field_type.as_deref(), Some("float"));
        assert_eq!(get("TAGS").field_type.as_deref(), Some("list"));
        assert_eq!(get("OPTS").field_type.as_deref(), Some("dict"));
        assert_eq!(get("UNIQUE").field_type.as_deref(), Some("set"));
        assert_eq!(get("PAIR").field_type.as_deref(), Some("tuple"));
        assert!(m.fields.iter().all(|f| f.name != "computed"));
        assert!(m.fields.iter().all(|f| f.name != "aliased"));
    }

    #[test]
    fn subscript_annotation_uses_head_and_complex_annotation_is_none() {
        let src = r#"
class Row:
    items: list[str]
    meta: "dict[str, int]"
    weird: str | None
"#;
        let graph = extract_plain_from_source(src, "mod");
        let m = model(&graph, "mod_Row");
        // Every AnnAssign gets a Field, regardless of annotation complexity.
        assert_eq!(m.fields.len(), 3);
        let get = |name: &str| m.fields.iter().find(|f| f.name == name).unwrap();
        assert_eq!(get("items").field_type.as_deref(), Some("list"));
        // A string-literal forward-reference annotation is a StringLiteral
        // expr, not a Subscript — correctly not resolved (never guessed).
        assert_eq!(get("meta").field_type, None);
        // `str | None` is a BinOp, not a Name/Attribute/Subscript head.
        assert_eq!(get("weird").field_type, None);
    }

    #[test]
    fn module_path_normalises_dots_to_underscores_in_model_name() {
        let graph = extract_plain_from_source("class Foo:\n    pass\n", "export.sepio_export");
        assert_eq!(graph.models.len(), 1);
        assert_eq!(graph.models[0].name, "export_sepio_export_Foo");
    }

    /// Count ledger rows with the given reason.
    fn count(rows: &[PlainResidual], reason: PlainResidualReason) -> usize {
        rows.iter().filter(|r| r.reason == reason).count()
    }

    #[test]
    fn module_constants_land_on_the_ledger_and_curie_shape_is_two_sided() {
        let src = r#"
HAS_PATHOPHYSIOLOGY = "dismech:has_pathophysiology"
URL = "https://example.org/x"
WIN = "C:\\temp\\x"
CLOCK = "12:30"
SPACED = "note: with a space"
COUNT = 3
a, b = 1, 2
"#;
        let (graph, rows) = extract_plain_from_source_with_residuals(src, "mod");
        // No classes or defs — the graph is empty; the ledger is not.
        assert!(graph.models.is_empty());
        assert_eq!(rows.len(), 7);
        // Exactly ONE CURIE row: the URL (rest starts with '/'), the
        // Windows path (backslash), the clock time (digit prefix), and the
        // spaced string (whitespace) must all stay ModuleConstant — the
        // can-it-stay-silent half of the shape check.
        assert_eq!(count(&rows, PlainResidualReason::CurieConstant), 1);
        assert_eq!(count(&rows, PlainResidualReason::ModuleConstant), 5);
        assert_eq!(count(&rows, PlainResidualReason::NonNameAssignTarget), 1);
        let curie = rows
            .iter()
            .find(|r| r.reason == PlainResidualReason::CurieConstant)
            .expect("curie row");
        // Prefix only — the local id is opaque and never parsed.
        assert_eq!(curie.detail.as_deref(), Some("dismech"));
        assert_eq!(curie.name.as_deref(), Some("HAS_PATHOPHYSIOLOGY"));
        assert_eq!(curie.context, None);
    }

    #[test]
    fn class_body_residuals_are_named_addressed_and_conserved() {
        let src = r#"
class Sample(Base, Generic[T]):
    ok: int
    weird: str | None
    fwd: "dict[str, int]"
    TAG = "GO:0001234"
    computed = some_call()
    a = b = 1

    class Inner:
        pass
"#;
        let (graph, rows) = extract_plain_from_source_with_residuals(src, "mod");
        let m = model(&graph, "mod_Sample");

        // Conservation, per site kind. AnnAssign: 3 seen = 3 fields
        // emitted (a field is ALWAYS emitted for a name target), of which
        // exactly 2 carry an UnresolvedAnnotation row.
        assert_eq!(count(&rows, PlainResidualReason::UnresolvedAnnotation), 2);
        // Assign: 3 seen = 1 literal field (TAG) + 1 NonLiteralAssign
        // (computed) + 1 NonNameAssignTarget (chained).
        assert_eq!(m.fields.len(), 4);
        assert_eq!(count(&rows, PlainResidualReason::NonLiteralAssign), 1);
        assert_eq!(count(&rows, PlainResidualReason::NonNameAssignTarget), 1);
        // TAG's field IS emitted as str — and its CURIE value channel gets
        // its own row, prefix-only.
        let tag = rows
            .iter()
            .find(|r| r.reason == PlainResidualReason::CurieConstant)
            .expect("class-level curie row");
        assert_eq!(tag.detail.as_deref(), Some("GO"));
        assert_eq!(tag.context.as_deref(), Some("Sample"));
        // Bases: 2 seen = 1 inherits edge (Base) + 1 UnresolvedBase
        // (Generic[T], detail = its expression kind).
        assert_eq!(m.inherits, vec!["Base".to_string()]);
        let base = rows
            .iter()
            .find(|r| r.reason == PlainResidualReason::UnresolvedBase)
            .expect("unresolved base row");
        assert_eq!(base.detail.as_deref(), Some("subscript"));
        // The nested class is named, not silently dropped.
        let nested = rows
            .iter()
            .find(|r| r.reason == PlainResidualReason::NestedClass)
            .expect("nested class row");
        assert_eq!(nested.name.as_deref(), Some("Inner"));
        // And the ledger is EXACTLY these rows — nothing extra, no lumping.
        assert_eq!(rows.len(), 7);
    }

    #[test]
    fn non_literal_assign_detail_names_the_call_and_falls_back_when_unresolvable() {
        let src = r#"
class Row:
    a = field(default_factory=list)
    b = some.module.factory()
    c = get_default()()
    d = (lambda: 1)()
"#;
        let (_, rows) = extract_plain_from_source_with_residuals(src, "mod");
        let details: Vec<&str> = rows
            .iter()
            .filter(|r| r.reason == PlainResidualReason::NonLiteralAssign)
            .filter_map(|r| r.detail.as_deref())
            .collect();
        assert_eq!(details.len(), 4);
        assert!(details.contains(&"call:field"));
        assert!(details.contains(&"call:factory"));
        // `get_default()()` — the callee is itself a call, not a
        // Name/Attribute, so it stays the generic tag rather than guessing.
        assert!(details.contains(&"call"));
        // `(lambda: 1)()` — same: the callee is a lambda expression.
        assert_eq!(details.iter().filter(|&&d| d == "call").count(), 2);
    }

    #[test]
    fn unparsable_source_lands_one_addressed_ledger_row() {
        let (graph, rows) =
            extract_plain_from_source_with_residuals("class Broken(:  # nope\n", "pkg.bad");
        assert!(graph.models.is_empty());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].reason, PlainResidualReason::UnparsableSource);
        assert_eq!(rows[0].module, "pkg.bad");
    }

    #[test]
    fn residual_ledger_never_changes_the_graph_half() {
        // The observation is strictly additive: the graph from the
        // with_residuals path must be identical to the plain path's, on a
        // fixture that exercises every residual reason at once.
        let src = r#"
X = "dismech:x"
class Sample(Generic[T]):
    weird: str | None
    computed = f()
    class Inner:
        pass
def helper():
    pass
"#;
        let plain = extract_plain_from_source(src, "mod");
        let (with_rows, rows) = extract_plain_from_source_with_residuals(src, "mod");
        assert_eq!(plain, with_rows);
        assert!(!rows.is_empty());
    }

    #[test]
    fn config_off_matches_default_extraction() {
        // The pinned equivalence: PlainDrillConfig::default() must be
        // byte-identical to the config-free path, on a fixture that
        // exercises the very rule the config controls (so this isn't
        // trivially true of an empty fixture).
        let src = r#"
class Row:
    items: list[str]
    meta: "dict[str, int]"
    weird: str | None
    also: int | None = None
"#;
        let via_default = extract_plain_from_source(src, "mod");
        let (via_config_default, _) =
            extract_plain_from_source_with_config(src, "mod", PlainDrillConfig::default());
        assert_eq!(via_default, via_config_default);
    }

    #[test]
    fn unwrap_optional_annotation_resolves_t_or_none_both_orders() {
        let src = r#"
class Row:
    a: str | None
    b: None | int
    c: list[str] | None
"#;
        let config = PlainDrillConfig {
            unwrap_optional_annotation: true,
            ..PlainDrillConfig::default()
        };
        let (graph, rows) = extract_plain_from_source_with_config(src, "mod", config);
        let m = model(&graph, "mod_Row");
        let get = |name: &str| m.fields.iter().find(|f| f.name == name).unwrap();
        // Each resolves to the SAME reading field_type_from_annotation
        // would give the inner type alone — not a special "optional"
        // marker, not a guess.
        assert_eq!(get("a").field_type.as_deref(), Some("str"));
        assert_eq!(get("b").field_type.as_deref(), Some("int"));
        assert_eq!(get("c").field_type.as_deref(), Some("list"));
        // All three sites resolved -> zero UnresolvedAnnotation residuals.
        assert_eq!(count(&rows, PlainResidualReason::UnresolvedAnnotation), 0);
    }

    #[test]
    fn unwrap_optional_annotation_never_guesses_a_chained_or_non_none_union() {
        let src = r#"
class Row:
    chained: str | int | None
    unrelated: int | str
"#;
        let config = PlainDrillConfig {
            unwrap_optional_annotation: true,
            ..PlainDrillConfig::default()
        };
        let (graph, rows) = extract_plain_from_source_with_config(src, "mod", config);
        let m = model(&graph, "mod_Row");
        let get = |name: &str| m.fields.iter().find(|f| f.name == name).unwrap();
        // `str | int | None` is BinOp(BinOp(str, |, int), |, None) at the
        // outer node -- the LEFT operand is a BinOp, not a bare type, so
        // optional_operand's shape check fails and this stays unresolved
        // rather than guessing which of str/int to keep.
        assert_eq!(get("chained").field_type, None);
        // `int | str` has no None operand at all -- untouched.
        assert_eq!(get("unrelated").field_type, None);
        assert_eq!(count(&rows, PlainResidualReason::UnresolvedAnnotation), 2);
    }

    #[test]
    fn unwrap_optional_annotation_is_config_gated_not_always_on() {
        // The exact same source, config OFF: both stay unresolved. This
        // is the inertness half of the exact-count promise -- the rule
        // must be OFF by default, not merely "usually off".
        let src = "class Row:
    a: str | None
";
        let (graph, rows) = extract_plain_from_source_with_residuals(src, "mod");
        let m = model(&graph, "mod_Row");
        assert_eq!(m.fields[0].field_type, None);
        assert_eq!(count(&rows, PlainResidualReason::UnresolvedAnnotation), 1);
    }

    const DJANGO_MODEL: &str = r#"
from django.conf import settings
from django.db import models
from django.db.models import CharField


class Document(models.Model):
    title = models.CharField(max_length=128, null=True)
    archived = models.BooleanField(default=False)
    added = models.DateTimeField(null=False)
    correspondent = models.ForeignKey(Correspondent, null=True, on_delete=models.SET_NULL)
    root = models.ForeignKey("self", null=True, on_delete=models.CASCADE)
    owner = models.ForeignKey(settings.AUTH_USER_MODEL, on_delete=models.CASCADE)
    tags = models.ManyToManyField("documents.Tag", blank=True)
    note = models.OneToOneField(to=Note, on_delete=models.CASCADE)
    weird = models.ForeignKey(to=resolve("x"), on_delete=models.CASCADE)
    flagged = models.BooleanField(null=flag_default())
    objects = models.Manager()
    bare = CharField(max_length=4)
    serialized = serializers.CharField()
"#;

    fn django_on() -> PlainDrillConfig {
        PlainDrillConfig {
            django_model_fields: true,
            ..PlainDrillConfig::default()
        }
    }

    #[test]
    fn django_model_fields_become_typed_and_relational_fields() {
        let (graph, rows) =
            extract_plain_from_source_with_config(DJANGO_MODEL, "documents.models", django_on());
        let m = model(&graph, "documents_models_Document");
        let get = |name: &str| {
            m.fields
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("missing field {name}"))
        };

        assert_eq!(get("title").field_type.as_deref(), Some("char"));
        assert_eq!(get("title").not_null, None, "null=True is nullable");
        assert_eq!(get("archived").field_type.as_deref(), Some("boolean"));
        assert_eq!(
            get("archived").not_null,
            Some(true),
            "Django defaults to NOT NULL"
        );
        assert_eq!(get("added").field_type.as_deref(), Some("datetime"));
        assert_eq!(get("added").not_null, Some(true), "null=False is NOT NULL");
        assert_eq!(
            get("flagged").not_null,
            None,
            "a non-literal null= is not guessed"
        );

        let corr = get("correspondent");
        assert_eq!(corr.relation_kind.as_deref(), Some("many2one"));
        assert_eq!(corr.target.as_deref(), Some("Correspondent"));
        assert_eq!(
            corr.field_type, None,
            "a relation never also carries field_type"
        );
        assert_eq!(
            get("root").target.as_deref(),
            Some("Document"),
            "\"self\" is the enclosing class"
        );
        assert_eq!(
            get("owner").target.as_deref(),
            Some("settings.AUTH_USER_MODEL")
        );
        let tags = get("tags");
        assert_eq!(tags.relation_kind.as_deref(), Some("many2many"));
        assert_eq!(tags.target.as_deref(), Some("documents.Tag"));
        assert_eq!(tags.not_null, None, "a ManyToManyField has no column");
        let note = get("note");
        assert_eq!(note.relation_kind.as_deref(), Some("one2one"));
        assert_eq!(
            note.target.as_deref(),
            Some("Note"),
            "to= is read like the first positional"
        );

        let weird = get("weird");
        assert_eq!(weird.relation_kind.as_deref(), Some("many2one"));
        assert_eq!(weird.target, None);
        assert_eq!(
            count(&rows, PlainResidualReason::UnresolvedRelationTarget),
            1
        );

        // Not Django model fields: a manager, a name imported bare, and a
        // DRF serializer field. Each stays a NonLiteralAssign row.
        for name in ["objects", "bare", "serialized"] {
            assert!(
                m.fields.iter().all(|f| f.name != name),
                "{name} must not be a field"
            );
        }
        assert_eq!(count(&rows, PlainResidualReason::NonLiteralAssign), 3);
        assert_eq!(m.fields.len(), 10);

        let t = expand(&ModelGraph {
            namespace: "paperless".to_string(),
            ..graph.clone()
        });
        let has =
            |s: &str, p: &str, o: &str| t.iter().any(|tr| tr.s == s && tr.p == p && tr.o == o);
        assert!(has(
            "paperless:documents_models_Document.correspondent",
            "relation_kind",
            "many2one"
        ));
        assert!(has(
            "paperless:documents_models_Document.correspondent",
            "target",
            "Correspondent"
        ));
        assert!(has(
            "paperless:documents_models_Document.title",
            "field_type",
            "char"
        ));
    }

    #[test]
    fn django_model_fields_are_off_by_default() {
        // The same source with the rule off: every models.X(...) stays a
        // NonLiteralAssign row and no field is emitted for it.
        let (graph, rows) =
            extract_plain_from_source_with_residuals(DJANGO_MODEL, "documents.models");
        let m = model(&graph, "documents_models_Document");
        assert!(m.fields.is_empty());
        assert_eq!(count(&rows, PlainResidualReason::NonLiteralAssign), 13);
        assert_eq!(
            count(&rows, PlainResidualReason::UnresolvedRelationTarget),
            0
        );
    }

    #[test]
    fn extract_plain_walks_a_tree_and_derives_module_names_from_paths() {
        let dir =
            std::env::temp_dir().join(format!("ruff_python_spo_plain_test_{}", std::process::id()));
        let sub = dir.join("export");
        std::fs::create_dir_all(&sub).expect("create tmp tree");
        std::fs::write(dir.join("graph.py"), "class Graph:\n    pass\n").expect("write graph.py");
        std::fs::write(sub.join("sepio_export.py"), "class Exporter:\n    pass\n")
            .expect("write sepio_export.py");

        let graph = extract_plain(&dir, "py");
        let names: Vec<&str> = graph.models.iter().map(|m| m.name.as_str()).collect();
        assert!(names.contains(&"graph_Graph"));
        assert!(names.contains(&"export_sepio_export_Exporter"));

        std::fs::remove_dir_all(&dir).ok();
    }
}
