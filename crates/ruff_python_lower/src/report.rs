//! What a run says about itself: the call graph as a Codegraph store, and the
//! slag report.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use ruff_codegraph::fnv;
use serde::Serialize;

use crate::Compiled;
use crate::config::Config;
use crate::lower::{Edge, Reason, Unit};

/// The four texts of a run, by file name.
pub fn files(config: &Config, compiled: &Compiled) -> BTreeMap<String, String> {
    let ns = &config.namespace;
    let mut out = BTreeMap::new();
    let (rows, residuals) = store(config, compiled);
    out.insert(format!("{ns}.rows.tsv"), rows);
    out.insert(format!("{ns}.residuals.tsv"), residuals);
    let mut table = String::from("#version 1\n#schema path\tfnv64\n");
    let mut modules: Vec<_> = compiled.slice.modules.iter().collect();
    modules.sort_by(|a, b| a.path.cmp(&b.path));
    for m in modules {
        let _ = writeln!(
            table,
            "{}\t{}",
            m.path,
            fnv::hex(fnv::fnv64(m.text.as_bytes()))
        );
    }
    out.insert(format!("{ns}.files.tsv"), table);
    let mut report = serde_json::to_string_pretty(&report(config, compiled)).unwrap_or_default();
    report.push('\n');
    out.insert(format!("{ns}.report.json"), report);
    out
}

fn symbol(config: &Config, compiled: &Compiled, unit: &crate::lower::Lowered) -> String {
    let ns = &config.namespace;
    let module = &compiled.slice.modules[unit.module].name;
    match &unit.unit {
        Unit::Method { model, name, nth } => {
            let defs = compiled.slice.methods[&(model.clone(), name.clone())].len();
            if nth + 1 == defs {
                format!("{ns}::{model}::{name}")
            } else {
                format!("{ns}::{module}::{model}::{name}")
            }
        }
        Unit::Function { name, .. } | Unit::Constant { name, .. } => {
            format!("{ns}::{module}::{name}")
        }
    }
}

/// Rows and residuals in the format `lance-graph-codegraph` reads. A call the
/// host answers is an `UNRESOLVED_CALL` with a residual, never an edge.
fn store(config: &Config, compiled: &Compiled) -> (String, String) {
    let mut rows = BTreeSet::new();
    let mut residuals = BTreeSet::new();
    let mut partial = false;
    for unit in &compiled.program.units {
        let subject = symbol(config, compiled, unit);
        let path = &compiled.slice.modules[unit.module].path;
        let (start, end) = unit.range;
        rows.insert(format!(
            "DEFINES\t{subject}\t{subject}\tRUFF_LOWER\t{path}\t{start}\t{end}\n"
        ));
        if unit.failed.is_some() {
            partial = true;
            residuals.insert(format!("BODY_NOT_STRUCTURED\t{subject}\n"));
        }
        for call in &unit.calls {
            let (start, end) = call.range;
            let (predicate, object) = match call.edge {
                Edge::Resolved => ("CALLS_RESOLVED", call.callee.as_str()),
                Edge::MayDispatch => ("MAY_DISPATCH", call.callee.as_str()),
                Edge::Host => {
                    residuals.insert(format!("CALLEE_NOT_NAMED\t{subject}\n"));
                    ("UNRESOLVED_CALL", "dynamic")
                }
            };
            rows.insert(format!(
                "{predicate}\t{subject}\t{object}\tRUFF_LOWER\t{path}\t{start}\t{end}\n"
            ));
        }
    }
    for unit in &compiled.program.units {
        let subject = symbol(config, compiled, unit);
        let path = &compiled.slice.modules[unit.module].path;
        let (start, end) = unit.range;
        for (_, any) in compiled
            .program
            .implements
            .iter()
            .filter(|(m, _)| *m == subject)
        {
            rows.insert(format!(
                "IMPLEMENTS\t{subject}\t{any}\tRUFF_LOWER\t{path}\t{start}\t{end}\n"
            ));
        }
    }
    let status = if partial { "PARTIAL" } else { "COMPLETE" };
    let mut text = format!(
        "#version 2\n#schema predicate\tsubject\tobject\tgrade\tfile\tstart\tend\nCRATE\t{}\t{status}\tDECLARED\t-\t-\t-\n",
        config.namespace
    );
    text.extend(rows);
    let mut out = String::from("#version 1\n#schema reason\tsubject\n");
    out.extend(residuals);
    (text, out)
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub source_revision: String,
    pub roots: Vec<String>,
    pub lowered: usize,
    pub not_lowered: usize,
    /// `qualified name` to `path:first-last`.
    pub units: BTreeMap<String, String>,
    /// Polyfill primitives the program uses.
    pub primitives: BTreeSet<String>,
    /// Generator functions that run up front, with the declared reason.
    pub eager_generators: BTreeMap<String, String>,
    pub slag: Vec<Slag>,
}

#[derive(Debug, Serialize)]
pub struct Slag {
    pub reason: &'static str,
    pub remedy: &'static str,
    pub count: usize,
    pub items: Vec<String>,
}

pub fn report(config: &Config, compiled: &Compiled) -> Report {
    let program = &compiled.program;
    let mut slag: BTreeMap<Reason, Vec<String>> = BTreeMap::new();
    for unit in &program.units {
        if let Some(why) = &unit.failed {
            slag.entry(why.reason).or_default().push(format!(
                "{} stops at {}: {}",
                unit.qualified, why.at, why.what
            ));
        }
    }
    for open in &program.open {
        slag.entry(open.reason)
            .or_default()
            .push(format!("{} at {}", open.what, open.at));
    }
    let not_lowered = program.units.iter().filter(|u| u.failed.is_some()).count();
    Report {
        source_revision: config.source_revision.clone(),
        roots: config.slice.roots.clone(),
        lowered: program.units.len() - not_lowered,
        not_lowered,
        units: program
            .units
            .iter()
            .map(|u| {
                let path = &compiled.slice.modules[u.module].path;
                (
                    symbol(config, compiled, u),
                    format!("{path}:{}-{}", u.lines.0, u.lines.1),
                )
            })
            .collect(),
        primitives: program.primitives.clone(),
        eager_generators: config
            .generators
            .eager
            .iter()
            .filter(|(name, _)| program.eager.contains(*name))
            .map(|(n, r)| (n.clone(), r.clone()))
            .collect(),
        slag: slag
            .into_iter()
            .map(|(reason, items)| Slag {
                reason: reason.as_str(),
                remedy: reason.remedy(),
                count: items.len(),
                items,
            })
            .collect(),
    }
}
