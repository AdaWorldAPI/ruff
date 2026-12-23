//! What a slice of models compiles to: overriding, `super()`, dispatch, the
//! boundary and the residuals. Two small modules stand for a framework's base
//! module and an extension of it.

use std::collections::BTreeSet;

use ruff_python_lower::config::Config;
use ruff_python_lower::{compile, emit, report};

const BASE: &str = r"
from odoo import api, models
from contextlib import contextmanager
from app.errors import AccessError

class Shape(models.Model):
    _name = 'shape'

    @api.model
    def total(self, shapes):
        return sum(shape.area() for shape in shapes)

    def area(self):
        return self.width * self.height

    def names(self):
        def each():
            for shape in self:
                yield shape.name
        return list(each())

class Circle(models.Model):
    _name = 'circle'

    def area(self):
        return self.radius ** 2

    def outside(self):
        self.recompute_everything()
        return self.env['shape'].total(self)

    def locked(self):
        with self.lock():
            pass

    @unheard_of
    def decorated(self):
        return 1

    def unknown(self):
        return mystery(1)

    @contextmanager
    def watched(self):
        before = self.radius
        yield
        self.changed = self.radius != before

    @contextmanager
    def each(self):
        for circle in self:
            yield

    def refused(self):
        try:
            self.width
        except AccessError:
            raise
";

const EXTENSION: &str = r"
from odoo import models

class Shape(models.Model):
    _inherit = 'shape'

    def area(self):
        return super().area() + 1
";

fn config(roots: &[&str], extra: &str) -> Config {
    toml::from_str(&format!(
        "namespace = 'demo'\nsource_env = 'X'\nsource_revision = 'r'\noutput = '.'\nharvest = '.'\n\
         [slice]\nroots = {roots:?}\nmodules = [{{ name = 'base', path = 'base.py' }}, {{ name = 'ext', path = 'ext.py' }}]\n{extra}"
    ))
    .unwrap()
}

/// The generated Rust, the rows of the store and the slag, as text.
fn run(config: &Config) -> (String, BTreeSet<String>, Vec<String>) {
    let read = |p: &str| Ok(if p == "base.py" { BASE } else { EXTENSION }.to_owned());
    let compiled = compile(config, &read).unwrap();
    let rows = report::files(config, &compiled)["demo.rows.tsv"]
        .lines()
        .map(|l| l.split('\t').take(3).collect::<Vec<_>>().join(" "))
        .collect();
    let slag = report::report(config, &compiled)
        .slag
        .iter()
        .flat_map(|s| s.items.iter().map(move |i| format!("{}: {i}", s.reason)))
        .collect();
    (emit::lib_rs(config, &compiled), rows, slag)
}

#[test]
fn an_extension_overrides_and_super_reaches_what_it_overrides() {
    let (code, rows, slag) = run(&config(&["shape.area"], ""));
    assert!(slag.is_empty(), "{slag:?}");
    // The table answers with the extension; the base keeps its own function.
    assert!(code.contains("rt::Method { model: \"shape\", name: \"area\", f: shape__area }"));
    assert!(code.contains("self::shape__area__0(ctx, rt::Args::new().pos("));
    assert!(
        rows.contains("CALLS_RESOLVED demo::shape::area demo::base::shape::area"),
        "{rows:?}"
    );
}

#[test]
fn a_receiver_the_source_does_not_name_may_be_any_model() {
    let (_, rows, _) = run(&config(&["shape.total"], ""));
    assert!(
        rows.contains("MAY_DISPATCH demo::shape::total demo::any::area"),
        "{rows:?}"
    );
    for model in ["shape", "circle"] {
        assert!(
            rows.contains(&format!("IMPLEMENTS demo::{model}::area demo::any::area")),
            "{rows:?}"
        );
    }
}

#[test]
fn a_call_that_leaves_the_slice_is_slag_until_it_is_declared() {
    let (code, rows, slag) = run(&config(&["circle.outside"], ""));
    assert_eq!(slag.len(), 1);
    assert!(
        slag[0].starts_with("method_not_resolved: recompute_everything at base.py:"),
        "{slag:?}"
    );
    assert!(
        code.contains("\"recompute_everything\""),
        "the call stays, and asks the host"
    );
    assert!(rows.contains("UNRESOLVED_CALL demo::circle::outside dynamic"));
    // `self.env['shape']` names the model, so this edge is certain.
    assert!(rows.contains("CALLS_RESOLVED demo::circle::outside demo::shape::total"));

    let (_, rows, slag) = run(&config(
        &["circle.outside"],
        "[boundary]\ncalls = ['recompute_everything']",
    ));
    assert!(slag.is_empty(), "{slag:?}");
    assert!(
        rows.contains("UNRESOLVED_CALL demo::circle::outside dynamic"),
        "a declared boundary is no edge either"
    );
}

#[test]
fn a_generator_needs_a_declaration() {
    let (code, _, slag) = run(&config(&["shape.names"], ""));
    assert_eq!(slag.len(), 1);
    assert!(
        slag[0].starts_with("generator_not_declared_eager:")
            && slag[0].contains("shape.names.each"),
        "{slag:?}"
    );
    assert!(code.contains("rt::call::not_lowered("));

    let eager = "[generators.eager]\n'shape.names.each' = 'list() reads it to its end'";
    let (code, _, slag) = run(&config(&["shape.names"], eager));
    assert!(slag.is_empty(), "{slag:?}");
    assert!(code.contains("yielded.push(") && !code.contains("not_lowered("));
}

#[test]
fn every_refusal_names_its_reason() {
    let (code, _, slag) = run(&config(
        &["circle.locked", "circle.decorated", "circle.unknown"],
        "",
    ));
    let reasons: BTreeSet<&str> = slag.iter().filter_map(|s| s.split(':').next()).collect();
    assert_eq!(
        reasons,
        BTreeSet::from([
            "syntax_not_in_subset",
            "decorator_not_known",
            "name_not_resolved"
        ]),
        "{slag:?}"
    );
    assert_eq!(code.matches("rt::call::not_lowered(").count(), 3);
}

#[test]
fn the_boundary_cuts_where_the_slice_defines_a_method() {
    let (code, rows, slag) = run(&config(&["shape.total"], "[boundary]\ncalls = ['area']"));
    assert!(slag.is_empty(), "{slag:?}");
    assert!(!code.contains("shape__area"));
    assert!(rows.contains("UNRESOLVED_CALL demo::shape::total dynamic"));
}

#[test]
fn a_context_manager_calls_the_body_where_it_yields() {
    let (code, _, slag) = run(&config(&["circle.watched"], ""));
    assert!(slag.is_empty(), "{slag:?}");
    let at = |text| {
        code.find(text)
            .unwrap_or_else(|| panic!("no {text} in {code}"))
    };
    assert!(at("l_before =") < at("&with_body") && at("&with_body") < at("\"changed\""));

    // The body of a `with` runs once.
    let (_, _, slag) = run(&config(&["circle.each"], ""));
    assert!(
        slag[0].contains("this yield of a context manager"),
        "{slag:?}"
    );
}

#[test]
fn an_application_exception_needs_a_declaration() {
    let (_, _, slag) = run(&config(&["circle.refused"], ""));
    assert!(slag[0].contains("app.errors.AccessError"), "{slag:?}");

    let declared = "[exceptions]\n'app.errors.AccessError' = 'app.errors.UserError'\n\
                    'app.errors.UserError' = 'Exception'\n'app.errors.Lost' = 'app.errors.AccessError'";
    let (code, _, slag) = run(&config(&["circle.refused"], declared));
    assert!(slag.is_empty(), "{slag:?}");
    // It and what derives from it, but not what it derives from.
    assert!(
        code.contains(".kind, \"app.errors.AccessError\" | \"app.errors.Lost\")"),
        "{code}"
    );
}

#[test]
fn a_root_outside_the_slice_is_an_error() {
    let config = config(&["shape.missing"], "");
    let read = |_: &str| Ok(BASE.to_owned());
    let error = compile(&config, &read).err().unwrap().to_string();
    assert!(error.contains("shape.missing"), "{error}");
}
