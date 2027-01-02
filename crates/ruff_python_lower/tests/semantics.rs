//! The lowered Rust of `data/semantics.py`, run and compared with what CPython
//! recorded for the same functions (`data/record.py`).
//!
//! `LOWER_BLESS=1` rewrites the committed Rust after a change to the compiler.

use std::path::Path;
use std::rc::Rc;

use ruff_python_lower::config::Config;
use ruff_python_lower::{Compiled, compile, emit, report};
use ruff_python_polyfill as rt;

#[path = "data/semantics.generated.rs"]
mod generated;

fn data(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn expected() -> Vec<(String, String)> {
    data("semantics.expected.tsv")
        .lines()
        .map(|l| {
            let (name, value) = l.split_once('\t').unwrap();
            (name.to_owned(), value.to_owned())
        })
        .collect()
}

fn compiled() -> (Config, Compiled) {
    let mut config: Config = toml::from_str(&data("semantics.toml")).unwrap();
    config.slice.roots = expected()
        .iter()
        .map(|(n, _)| format!("semantics.{n}"))
        .collect();
    let compiled = compile(&config, &|p| Ok(data(p))).unwrap();
    (config, compiled)
}

#[test]
fn the_committed_rust_is_current() {
    let (config, compiled) = compiled();
    let code = emit::lib_rs(&config, &compiled);
    if std::env::var_os("LOWER_BLESS").is_some() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/semantics.generated.rs");
        std::fs::write(path, &code).unwrap();
    }
    assert!(
        code == data("semantics.generated.rs"),
        "run with LOWER_BLESS=1 and review the diff"
    );
}

#[test]
fn every_case_agrees_with_cpython() {
    let host = Rc::new(rt::MemoryHost::default());
    let ctx = rt::Ctx::new(host, generated::METHODS, 12)
        .with_classes(generated::CLASSES)
        .with_names(generated::NAMES);
    let mut wrong = Vec::new();
    for (name, python) in expected() {
        let f = generated::FUNCTIONS
            .iter()
            .find(|(n, _)| *n == format!("semantics.{name}"))
            .unwrap()
            .1;
        let mut said = String::new();
        let rust = match f(&ctx, rt::Args::new()) {
            Ok(v) => rt::format::repr(&v),
            Err(e) => {
                // What it could not do is said where the two differ.
                said = format!(" ({})", e.message);
                format!("!{}", e.kind)
            }
        };
        // Syntax the compiler refuses, and a value the runtime has not: both must
        // raise, and nothing may catch that.
        let python = if name.starts_with("case_not_lowered_is_") {
            "!NotLoweredError".into()
        } else {
            python
        };
        if rust != python {
            wrong.push(format!("{name}\n  rust   {rust}{said}\n  python {python}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn sum_follows_the_python_version() {
    let sum = |python_minor| {
        let ctx = rt::Ctx::new(Rc::new(rt::MemoryHost::default()), &[], python_minor);
        let tenths = rt::Value::list(vec![rt::Value::Float(0.1); 10]);
        rt::format::repr(&rt::builtins::call(&ctx, "sum", rt::Args::new().pos(tenths)).unwrap())
    };
    assert_eq!(
        (sum(11), sum(12)),
        ("0.9999999999999999".into(), "1.0".into())
    );
}

#[test]
fn what_is_not_lowered_is_reported() {
    let (config, compiled) = compiled();
    let report = report::report(&config, &compiled);
    assert_eq!(report.not_lowered, 6);
    let slag: Vec<String> = report
        .slag
        .iter()
        .flat_map(|s| s.items.iter().map(move |i| format!("{}: {i}", s.reason)))
        .collect();
    for (reason, what) in [
        ("syntax_not_in_subset", "an f-string with ="),
        ("name_not_resolved", "semantics.TWICE"),
    ] {
        let found = slag
            .iter()
            .any(|s| s.starts_with(reason) && s.ends_with(what));
        assert!(found, "no {reason} {what} in {slag:?}");
    }

    let files = report::files(&config, &compiled);
    let rows = &files["semantics.rows.tsv"];
    assert!(rows.contains("CRATE\tsemantics\tPARTIAL\t"));
    assert!(rows.contains(
        "CALLS_RESOLVED\tsemantics::semantics::case_round\tsemantics::semantics::numbers\t"
    ));
    let residuals = &files["semantics.residuals.tsv"];
    assert_eq!(
        residuals
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect::<Vec<_>>(),
        [
            "BODY_NOT_STRUCTURED\tsemantics::semantics.Shadowing::shown",
            "BODY_NOT_STRUCTURED\tsemantics::semantics::case_not_lowered_is_a_name_bound_twice",
            "BODY_NOT_STRUCTURED\tsemantics::semantics::case_not_lowered_is_an_error",
            "BODY_NOT_STRUCTURED\tsemantics::semantics::case_not_lowered_is_an_import_read_by_another_branch",
            "BODY_NOT_STRUCTURED\tsemantics::semantics::case_not_lowered_is_an_import_that_may_not_happen",
            "BODY_NOT_STRUCTURED\tsemantics::semantics::import_for_what_is_around",
            // It calls what the object was given.
            "CALLEE_NOT_NAMED\tsemantics::semantics.Bag::__getitem__",
            "CALLEE_NOT_NAMED\tsemantics::semantics::case_not_lowered_is_a_tuple_with_names_that_is_replaced",
        ]
    );
}
