//! What a run says about itself: the call graph as a Codegraph store, and the
//! slag report.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use ruff_codegraph::fnv;
use ruff_python_polyfill::call::GETTER;
use ruff_spo_triplet::{Predicate, Provenance, Triple, to_ndjson};
use serde::Serialize;

use crate::Compiled;
use crate::config::Config;
use crate::lower::{Edge, Reason};

/// The six texts of a run, by file name.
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
    let crossings = crossings(config, compiled);
    out.insert(
        format!("{ns}.boundary.tsv"),
        boundary(config, compiled, &crossings),
    );
    let mut table = String::from("#version 1\n#schema module\tterm\n");
    for (module, term) in &compiled.program.terms {
        let _ = writeln!(table, "{module}\t{}", serde_json::json!(term));
    }
    out.insert(format!("{ns}.terms.tsv"), table);
    let facts = facts(config, compiled, &crossings);
    out.insert(format!("{ns}.boundary.spo.ndjson"), to_ndjson(&facts));
    let mut report = serde_json::to_string_pretty(&report(config, compiled)).unwrap_or_default();
    report.push('\n');
    out.insert(format!("{ns}.report.json"), report);
    out
}

fn symbol(config: &Config, compiled: &Compiled, unit: &crate::lower::Lowered) -> String {
    crate::lower::symbol(&compiled.slice, &config.namespace, &unit.unit)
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

/// What the host answers, with the qualified names of the functions that ask.
type Crossings<'a> = BTreeMap<&'a str, BTreeSet<&'a str>>;

fn crossings<'a>(config: &'a Config, compiled: &'a Compiled) -> Crossings<'a> {
    let mut callers = Crossings::new();
    for name in &config.boundary.calls {
        callers.entry(name).or_default();
    }
    for function in &config.boundary.functions {
        let name = config.boundary.asked(function);
        callers.entry(name).or_default();
    }
    // The stub of what was not lowered asks nobody.
    let lowered = compiled.program.units.iter().filter(|u| u.failed.is_none());
    for unit in lowered {
        for call in unit.calls.iter().filter(|c| c.edge == Edge::Host) {
            if let Some((_, name)) = call.callee.rsplit_once("::") {
                callers.entry(name).or_default().insert(&unit.qualified);
            }
        }
    }
    callers
}

/// A method as the harvest of the source names it.
pub(crate) fn iri(ns: &str, model: &str, name: &str) -> String {
    let name = name.trim_end_matches(GETTER);
    format!("{ns}:{}.{name}", model.replace('.', "_"))
}

/// The same as facts of the closed vocabulary, named as the harvest of the
/// source names them: `odoo:account_move._post`.
fn facts(config: &Config, compiled: &Compiled, callers: &Crossings<'_>) -> Vec<Triple> {
    let ns = &config.namespace;
    let method = |model: &str, name: &str| iri(ns, model, name);
    // A declared `model.method` names its model itself.
    let crossed = |name: &str| match name.rsplit_once('.') {
        Some((model, name)) => method(model, name),
        None => method("any", name),
    };
    let known = Provenance::Authoritative;
    let mut facts = Vec::new();
    for (name, callers) in callers {
        let any = crossed(name);
        for caller in callers {
            let (model, own) = caller.rsplit_once('.').unwrap_or(("", caller));
            let caller = method(model, own);
            facts.push(Triple::new(caller, Predicate::CrossesTo, &any, known));
        }
        if config.boundary.instead.contains_key(*name) {
            let owns = compiled.slice.models_with(name).map(|m| method(m, name));
            for own in owns.chain(name.contains('.').then(|| any.clone())) {
                facts.push(Triple::new(
                    own,
                    Predicate::AnsweredBy,
                    "layer:instead",
                    known,
                ));
            }
        }
        for layer in compiled.slice.layers(name).0 {
            let layer = format!("layer:{layer}");
            facts.push(Triple::new(&any, Predicate::AnsweredBy, layer, known));
        }
    }
    for (name, _, _) in &compiled.slice.cut {
        let (class, member) = name.rsplit_once('.').unwrap_or(("", name));
        facts.push(Triple::new(
            method(class, member),
            Predicate::AnsweredBy,
            "layer:instead",
            known,
        ));
    }
    for (name, _, _) in by_hand(config, compiled) {
        let name = format!("{ns}:{name}");
        facts.push(Triple::new(
            name,
            Predicate::AnsweredBy,
            "layer:hand",
            known,
        ));
    }
    facts
}

/// What the host answers, declared or not. `INSTEAD`: the slice has such a
/// method and the declared reason says why it is cut off. Otherwise the kind is
/// the layer of the intake that defines it, or `NOT_FOUND`. `BY_HAND`: neither
/// the slice nor the host, but the runtime, where the reason is the primitive.
fn boundary(config: &Config, compiled: &Compiled, callers: &Crossings<'_>) -> String {
    let declares = |name: &str| {
        let mut functions = config.boundary.functions.iter();
        config.boundary.answers(name)
            || config.boundary.answers_member(name)
            || functions.any(|f| f.rsplit('.').next() == Some(name))
    };
    let mut out = String::from("#version 1\n#schema name\tkind\tcallers\tdefined\treason\n");
    for (name, asked) in callers {
        let (kind, places, reason) = match config.boundary.instead.get(*name) {
            Some(reason) => ("INSTEAD".into(), compiled.slice.places(name), &**reason),
            None => {
                let (layers, places) = compiled.slice.layers(name);
                let layers: Vec<&str> = layers.into_iter().collect();
                let kind = match layers.join("+") {
                    none if none.is_empty() => "NOT_FOUND".to_owned(),
                    layers => layers.to_uppercase(),
                };
                let reason = if declares(name) { "-" } else { "undeclared" };
                (kind, places, reason)
            }
        };
        let places = match places.join(",") {
            none if none.is_empty() => "-".to_owned(),
            places => places,
        };
        let asked = asked.len();
        let _ = writeln!(out, "{name}\t{kind}\t{asked}\t{places}\t{reason}");
    }
    for (name, places, reason) in &compiled.slice.cut {
        let places = places.join(",");
        let _ = writeln!(out, "{name}\tINSTEAD\t-\t{places}\t{reason}");
    }
    for (name, primitive, places) in by_hand(config, compiled) {
        let places = places.join(",");
        let _ = writeln!(out, "{name}\tBY_HAND\t-\t{places}\t{primitive}");
    }
    out
}

/// What the source defines and the program has from the runtime all the same,
/// written there by hand: the name, the primitive that an alias makes of it, and
/// where the source has it.
fn by_hand<'a>(
    config: &'a Config,
    compiled: &'a Compiled,
) -> impl Iterator<Item = (&'a String, &'a str, Vec<String>)> {
    let used = &compiled.program.primitives;
    let of_records = compiled.slice.by_runtime.iter();
    let of_records = of_records.map(|(name, place)| (name, "records", vec![place.clone()]));
    let aliased = config.aliases.iter().filter_map(move |(name, primitive)| {
        let within = |used: &String| {
            let rest = used.strip_prefix(primitive.as_str());
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        };
        let places = compiled.slice.defined(name.rsplit('.').next()?);
        (used.iter().any(within) && !places.is_empty()).then_some((name, &**primitive, places))
    });
    aliased.chain(of_records)
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub source_revision: String,
    pub roots: Vec<String>,
    /// `slice.named`, where the config has any.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub named: Vec<String>,
    /// `slice.apart`, likewise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub apart: Vec<String>,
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
        named: config.slice.named.clone(),
        apart: config.slice.apart.clone(),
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
