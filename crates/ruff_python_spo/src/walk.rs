//! Class-body walk: turn a `StmtClassDef` into a [`RawClass`].
//!
//! Mirrors `ruff_ruby_spo`'s manual class-body dispatch — no visitor trait at
//! this level, just a match over the body statements. A class is treated as an
//! Odoo model when it either subclasses `models.{Model,AbstractModel,
//! TransientModel}` or declares `_name` / `_inherit`.

use ruff_python_ast::{Arguments, Expr, ExprCall, Stmt, StmtAssign, StmtClassDef};

use crate::functions::{Frontend, analyze_method};
use crate::{BoolKwarg, RawClass, RawField, bool_literal, expr_str, name_id};

/// Walk a class definition into a [`RawClass`], or `None` if it isn't a model.
pub(crate) fn walk_class(class: &StmtClassDef) -> Option<RawClass> {
    let mut name = None;
    let mut inherits = Vec::new();
    let mut fields = Vec::new();
    let mut methods = Vec::new();
    let mut is_model = is_model_base(class);
    let mut auto = BoolKwarg::Absent;

    for stmt in &class.body {
        match stmt {
            Stmt::Assign(assign) => {
                if let Some(target) = single_name_target(assign) {
                    match target {
                        "_name" => {
                            if let Some(value) = expr_str(&assign.value) {
                                name = Some(value);
                                is_model = true;
                            }
                        }
                        "_inherit" => {
                            inherits.extend(string_or_list(&assign.value));
                            is_model = true;
                        }
                        "_auto" => {
                            auto = bool_literal(&assign.value)
                                .map_or(BoolKwarg::Opaque, BoolKwarg::Literal);
                        }
                        _ => {
                            if let Some(field) = field_from_assign(target, &assign.value) {
                                // A later assignment in the same class body
                                // replaces the earlier one entirely (Python
                                // rebinds the attribute; Odoo merges field
                                // attributes only across classes).
                                fields.retain(|f: &RawField| f.name != field.name);
                                fields.push(field);
                            }
                        }
                    }
                }
            }
            Stmt::FunctionDef(func) => methods.push(analyze_method(func, Frontend::Odoo)),
            _ => {}
        }
    }

    // A class that defines a model without assigning `_auto` takes its base's
    // default: an `AbstractModel` has no table, any other model has one. A
    // reopen (`_inherit` only) leaves it to the defining class.
    if auto == BoolKwarg::Absent && name.is_some() {
        auto = BoolKwarg::Literal(!is_abstract_base(class));
    }
    is_model.then_some(RawClass {
        name,
        inherits,
        fields,
        methods,
        source: 0,
        auto,
    })
}

/// `True` if the class subclasses one of the Odoo model base classes.
fn is_model_base(class: &StmtClassDef) -> bool {
    class
        .arguments
        .as_deref()
        .is_some_and(|args| args.args.iter().any(is_models_base))
}

/// `True` if the class subclasses `models.AbstractModel`, whose `_auto` is
/// `False`: Odoo creates no table for it.
fn is_abstract_base(class: &StmtClassDef) -> bool {
    class.arguments.as_deref().is_some_and(|args| {
        args.args.iter().any(|base| {
            matches!(base, Expr::Attribute(attr)
                if name_id(&attr.value) == Some("models")
                    && attr.attr.id.as_str() == "AbstractModel")
        })
    })
}

/// `True` for a base expression of the form `models.Model` /
/// `models.AbstractModel` / `models.TransientModel` / `models.BaseModel`.
fn is_models_base(expr: &Expr) -> bool {
    let Expr::Attribute(attr) = expr else {
        return false;
    };
    name_id(&attr.value) == Some("models")
        && matches!(
            attr.attr.id.as_str(),
            "Model" | "AbstractModel" | "TransientModel" | "BaseModel"
        )
}

/// The single LHS identifier of `x = ...`, or `None` for tuple/multiple targets.
fn single_name_target(assign: &StmtAssign) -> Option<&str> {
    match assign.targets.as_slice() {
        [target] => name_id(target),
        _ => None,
    }
}

/// `_inherit = 'a.b'` (string) or `_inherit = ['a.b', 'c.d']` (list) → a list.
fn string_or_list(value: &Expr) -> Vec<String> {
    match value {
        Expr::StringLiteral(s) => vec![s.value.to_str().to_string()],
        Expr::List(list) => list.elts.iter().filter_map(expr_str).collect(),
        _ => Vec::new(),
    }
}

/// Build a [`RawField`] from `name = fields.K(...)`, capturing `compute=`.
/// Returns `None` for non-`fields.*` assignments (`_order`, `models.Constraint`,
/// plain constants, …).
fn field_from_assign(name: &str, value: &Expr) -> Option<RawField> {
    let Expr::Call(call) = value else {
        return None;
    };
    let Expr::Attribute(func) = &*call.func else {
        return None;
    };
    if name_id(&func.value) != Some("fields") {
        return None;
    }
    let kind = func.attr.id.as_str();
    let (target, inverse_name, relation_kind) = relation_target_inverse(kind, &call.arguments);
    // Scalar fields record their constructor as `field_type`; relational
    // fields carry it on `relation_kind` instead (mutually exclusive, so a
    // field never emits both — see `ruff_spo_triplet::Field::field_type`).
    let field_type = relation_kind.is_none().then(|| kind.to_lowercase());
    Some(RawField {
        name: name.to_string(),
        compute: call
            .arguments
            .find_keyword("compute")
            .and_then(|kw| expr_str(&kw.value)),
        target,
        inverse_name,
        relation_kind,
        field_type,
        stored: BoolKwarg::of(call, "store"),
        required: BoolKwarg::of(call, "required"),
        attachment: BoolKwarg::of(call, "attachment"),
        digits: float_digits(kind, call),
        related: BoolKwarg::enabling_of(call, "related"),
        computed: BoolKwarg::enabling_of(call, "compute"),
    })
}

/// Read a field constructor's `digits=` as [`BoolKwarg::setting_of`] does,
/// with Odoo's Float signature and default. A Float takes `digits` and
/// `min_display_digits` as its second and third positional arguments, and a
/// starred positional argument may hold either, so it leaves both open.
/// `min_display_digits` without `digits` sets `digits=False`, which is not
/// `None`, so it counts as set; with an explicit `digits=None` beside it,
/// which one wins is left open.
fn float_digits(kind: &str, call: &ExprCall) -> BoolKwarg {
    let args = &call.arguments.args;
    let float = kind == "Float";
    if float && args.iter().any(Expr::is_starred_expr) {
        return BoolKwarg::Opaque;
    }
    let positional = |index: usize| if float { args.get(index) } else { None };
    let digits = match positional(1) {
        Some(value) => BoolKwarg::setting(value),
        None => BoolKwarg::setting_of(call, "digits"),
    };
    let display =
        positional(2).is_some() || call.arguments.find_keyword("min_display_digits").is_some();
    if !display {
        return digits;
    }
    match digits {
        BoolKwarg::Absent => BoolKwarg::Literal(true),
        BoolKwarg::Literal(false) => BoolKwarg::Opaque,
        set_or_opaque => set_or_opaque,
    }
}

/// Resolve a relational field's comodel (`target`), its cardinality
/// (`relation_kind`, lowercased — `many2one` / `one2many` / `many2many`),
/// and, for One2many, its inverse field name. Handles both Odoo forms: the
/// comodel as a leading positional string or a `comodel_name=` kwarg; the
/// One2many inverse as the second positional or an `inverse_name=` kwarg.
/// Non-relational kinds yield `(None, None, None)`; `Many2many`, whose
/// inverse is a join table rather than a field, yields no inverse but does
/// carry its kind (the only signal that separates it from a `Many2one`).
fn relation_target_inverse(
    kind: &str,
    args: &Arguments,
) -> (Option<String>, Option<String>, Option<String>) {
    let comodel = || {
        args.find_keyword("comodel_name")
            .and_then(|kw| expr_str(&kw.value))
            .or_else(|| args.find_positional(0).and_then(expr_str))
    };
    match kind {
        "Many2one" | "Many2many" => (comodel(), None, Some(kind.to_lowercase())),
        "One2many" => {
            let inverse = args
                .find_keyword("inverse_name")
                .and_then(|kw| expr_str(&kw.value))
                .or_else(|| args.find_positional(1).and_then(expr_str));
            (comodel(), inverse, Some(kind.to_lowercase()))
        }
        _ => (None, None, None),
    }
}
