//! Who else has a say in what was compiled: the sources outside the slice that
//! redefine a compiled method or a field of its model, or add a method that the
//! framework calls by itself or a column that it keeps up to date. One record can belong to several
//! parts of an application, each with its own methods on it, and a program that
//! runs beside them must know which ones it does not have.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use anyhow::Result;
use ruff_spo_triplet::{Predicate, Provenance, Triple, to_ndjson};

use crate::config::Config;
use crate::lower::Unit;
use crate::source::{Member, Module};
use crate::{Compiled, report};

/// How a definition outside the slice takes part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// It redefines a compiled method.
    Method,
    /// It redefines a field that the slice declares.
    Field,
    /// A new field with a column that follows a rule: what is compiled changes
    /// the record and leaves it as it was.
    Computed,
    /// The framework calls it: the name of the `api` decorator.
    Hook(&'static str),
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Method => "method",
            Self::Field => "field",
            Self::Computed => "computed",
            Self::Hook(hook) => hook,
        }
    }
}

/// One definition outside the slice.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Override {
    pub model: String,
    pub name: String,
    pub kind: Kind,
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

/// Search the files `paths` that match a pattern of `slice.others` for who has a
/// say in what the roots reach.
pub fn find(
    config: &Config,
    compiled: &Compiled,
    paths: &[String],
    read: &dyn Fn(&str) -> Result<String>,
) -> Result<Vec<Override>> {
    let program = &compiled.program;
    let of = |unit: &Unit| !program.named.contains(unit);
    find_of(config, compiled, paths, read, &of)
}

/// The same for what a method of `slice.apart` reaches and no root does.
pub fn behind(
    config: &Config,
    compiled: &Compiled,
    paths: &[String],
    read: &dyn Fn(&str) -> Result<String>,
) -> Result<Vec<Override>> {
    let of = |unit: &Unit| compiled.program.behind.contains(unit);
    find_of(config, compiled, paths, read, &of)
}

fn find_of(
    config: &Config,
    compiled: &Compiled,
    paths: &[String],
    read: &dyn Fn(&str) -> Result<String>,
    of: &dyn Fn(&Unit) -> bool,
) -> Result<Vec<Override>> {
    // Also of the models that inherit it.
    let heirs: BTreeMap<&str, BTreeSet<String>> = compiled
        .slice
        .parents
        .keys()
        .map(|model| (model.as_str(), compiled.slice.heirs(model)))
        .collect();
    let mut known: BTreeSet<(&str, &str)> = BTreeSet::new();
    for unit in &compiled.program.units {
        if let Unit::Method { model, name, .. } = &unit.unit
            && of(&unit.unit)
        {
            known.insert((model, name));
            let heirs = heirs.get(model.as_str()).into_iter().flatten();
            known.extend(heirs.map(|heir| (heir.as_str(), name.as_str())));
        }
    }
    // What the framework calls matters on the models that code was compiled for.
    let models: BTreeSet<&str> = known.iter().map(|(model, _)| *model).collect();
    let own = compiled.slice.modules.iter().flat_map(Module::members);
    let fields: BTreeSet<(String, String)> = own
        .filter(|m| m.is_field && models.contains(m.model.as_str()))
        .map(|m| (m.model, m.name))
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
        for member in module.members() {
            let Member { model, name, .. } = &member;
            let hooks = member.hooks.iter().map(|hook| Kind::Hook(hook));
            let kinds: Vec<Kind> = if known.contains(&(model.as_str(), name.as_str())) {
                std::iter::once(Kind::Method).chain(hooks).collect()
            } else if member.is_field && fields.contains(&(model.clone(), name.clone())) {
                vec![Kind::Field]
            } else if member.follows && models.contains(model.as_str()) {
                vec![Kind::Computed]
            } else if models.contains(model.as_str()) {
                hooks.collect()
            } else {
                continue;
            };
            found.extend(kinds.into_iter().map(|kind| Override {
                model: model.clone(),
                name: name.clone(),
                kind,
                group: group.clone(),
                place: member.place.clone(),
            }));
        }
    }
    Ok(found.into_iter().collect())
}

/// The table and the facts, by file name. A fact names the other definition
/// with its group: `odoo:hr_timesheet/account_analytic_line.write`.
pub fn files(config: &Config, found: &[Override]) -> [(String, String); 2] {
    let ns = &config.namespace;
    let mut table = String::from("#version 1\n#schema model\tname\tkind\tgroup\tdefined\n");
    let mut facts = Vec::new();
    for o in found {
        let kind = o.kind.as_str();
        let _ = writeln!(
            table,
            "{}\t{}\t{kind}\t{}\t{}",
            o.model, o.name, o.group, o.place
        );
        let own = report::iri(ns, &o.model, &o.name);
        let theirs = report::iri(ns, &format!("{}/{}", o.group, o.model), &o.name);
        let known = Provenance::Authoritative;
        facts.push(match o.kind {
            Kind::Method | Kind::Field => {
                Triple::new(theirs, Predicate::VirtuallyOverrides, own, known)
            }
            Kind::Computed => {
                let model = format!("{ns}:{}", o.model.replace('.', "_"));
                Triple::new(model, Predicate::HasField, theirs, known)
            }
            Kind::Hook(hook) => {
                let model = format!("{ns}:{}", o.model.replace('.', "_"));
                let when = format!("{hook}:{theirs}");
                Triple::new(model, Predicate::HasCallback, when, known)
            }
        });
    }
    [
        (format!("{ns}.overrides.tsv"), table),
        (format!("{ns}.overrides.spo.ndjson"), to_ndjson(&facts)),
    ]
}
