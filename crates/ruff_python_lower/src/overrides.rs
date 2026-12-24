//! Who else defines what was compiled: the sources outside the slice that
//! redefine a compiled method of a model. One record can belong to several
//! parts of an application, each with its own methods on it, and a program that
//! runs beside them must know which ones it does not have.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use anyhow::Result;
use ruff_spo_triplet::{Predicate, Provenance, Triple, to_ndjson};

use crate::config::Config;
use crate::lower::Unit;
use crate::source::Module;
use crate::{Compiled, report};

/// One definition outside the slice.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Override {
    pub model: String,
    pub method: String,
    /// The part of the application it belongs to: what the first `*` of the
    /// pattern stands for in its path.
    pub group: String,
    /// `path:line`.
    pub place: String,
}

/// The part of `path` that the first `*` of `pattern` stands for. A `*` does
/// not match a `/`.
fn group(pattern: &str, path: &str) -> Option<String> {
    let (wanted, given): (Vec<_>, Vec<_>) =
        (pattern.split('/').collect(), path.split('/').collect());
    let mut group = None;
    for (wanted, given) in wanted.iter().zip(&given) {
        match wanted.split_once('*') {
            None if wanted == given => {}
            Some((before, after)) => {
                let inner = given.strip_prefix(before)?.strip_suffix(after)?;
                group.get_or_insert_with(|| inner.to_owned());
            }
            None => return None,
        }
    }
    group.filter(|_| wanted.len() == given.len())
}

/// Search the files `paths` that match a pattern of `slice.others`.
pub fn find(
    config: &Config,
    compiled: &Compiled,
    paths: &[String],
    read: &dyn Fn(&str) -> Result<String>,
) -> Result<Vec<Override>> {
    let known: BTreeSet<(&str, &str)> = compiled
        .program
        .units
        .iter()
        .filter_map(|unit| match &unit.unit {
            Unit::Method { model, name, .. } => Some((model.as_str(), name.as_str())),
            _ => None,
        })
        .collect();
    let mut found = BTreeSet::new();
    for path in paths {
        let patterns = &config.slice.others;
        let Some(group) = patterns.iter().find_map(|pattern| group(pattern, path)) else {
            continue;
        };
        if config.slice.modules.iter().any(|m| m.path == *path) {
            continue;
        }
        let module = Module::new(path, path, read(path)?)?;
        for (model, method, place) in module.model_methods() {
            if known.contains(&(model.as_str(), method.as_str())) {
                found.insert(Override {
                    model,
                    method,
                    group: group.clone(),
                    place,
                });
            }
        }
    }
    Ok(found.into_iter().collect())
}

/// The table and the facts, by file name. A fact names the overriding method
/// with its group: `odoo:hr_timesheet/account_analytic_line.write`.
pub fn files(config: &Config, found: &[Override]) -> [(String, String); 2] {
    let ns = &config.namespace;
    let mut table = String::from("#version 1\n#schema model\tmethod\tgroup\tdefined\n");
    let mut facts = Vec::new();
    for o in found {
        let _ = writeln!(table, "{}\t{}\t{}\t{}", o.model, o.method, o.group, o.place);
        let own = report::iri(ns, &o.model, &o.method);
        let theirs = report::iri(ns, &format!("{}/{}", o.group, o.model), &o.method);
        let (p, known) = (Predicate::VirtuallyOverrides, Provenance::Authoritative);
        facts.push(Triple::new(theirs, p, own, known));
    }
    [
        (format!("{ns}.overrides.tsv"), table),
        (format!("{ns}.overrides.spo.ndjson"), to_ndjson(&facts)),
    ]
}
