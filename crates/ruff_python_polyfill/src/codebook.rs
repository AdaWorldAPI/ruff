//! The codebook of a program: each name that its source says has a place, and what a
//! model does under a name is found by both places, without comparing a text.
//!
//! ```text
//! model ── row ──►  presence, one bit for each name  ── rank ──►  the method
//! name  ── bit ──►
//! ```
//!
//! The compiler writes a [`Name`] wherever the source reads an attribute or calls a
//! method. A text that only the run knows is looked up in the dictionary once.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::ops::Deref;
use std::sync::{Mutex, PoisonError};

use crate::call::{ANY_MODEL, GETTER, Method};
use crate::value::Records;

/// The place of what has none.
const NOWHERE: u16 = u16::MAX;

/// A name of the source with its place in the codebook of the program.
#[derive(Clone, Copy)]
pub struct Name {
    at: u16,
    text: &'static str,
}

impl Name {
    /// The name at this place of the codebook, as the compiler writes it.
    #[must_use]
    pub const fn new(at: u16, text: &'static str) -> Self {
        Self { at, text }
    }

    #[must_use]
    pub const fn text(self) -> &'static str {
        self.text
    }
}

/// A name that no codebook was asked for.
impl From<&'static str> for Name {
    fn from(text: &'static str) -> Self {
        Self::new(NOWHERE, text)
    }
}

impl Deref for Name {
    type Target = str;

    fn deref(&self) -> &str {
        self.text
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.text.fmt(f)
    }
}

/// Where the model of a recordset is in the program, once somebody asked.
#[derive(Clone)]
pub struct Place(Cell<u16>);

impl Default for Place {
    fn default() -> Self {
        Self(Cell::new(NOWHERE))
    }
}

impl fmt::Debug for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Place")
    }
}

/// The names that a model has methods or getters of, as bits, and for those that are
/// there the place of the method in the table, in the order of the bits.
#[derive(Default)]
struct Row {
    present: Vec<u64>,
    /// How many bits are before each word.
    before: Vec<u32>,
    at: Vec<u32>,
}

impl Row {
    fn new(words: usize, mut all: Vec<(usize, u32)>) -> Self {
        all.sort_unstable();
        let mut row = Self {
            present: vec![0; words],
            before: Vec::with_capacity(words),
            at: all.iter().map(|(_, at)| *at).collect(),
        };
        for (bit, _) in all {
            row.present[bit / 64] |= 1 << (bit % 64);
        }
        let mut sum = 0;
        for word in &row.present {
            row.before.push(sum);
            sum += word.count_ones();
        }
        row
    }

    fn get(&self, bit: usize) -> Option<usize> {
        let word = *self.present.get(bit / 64)?;
        let mask = 1 << (bit % 64);
        if word & mask == 0 {
            return None;
        }
        let rank = self.before[bit / 64] + (word & (mask - 1)).count_ones();
        self.at.get(rank as usize).map(|at| *at as usize)
    }
}

/// The table of methods by places.
pub(crate) struct Codebook {
    methods: &'static [Method],
    names: HashMap<&'static str, u16>,
    /// How many of them the program said. The place that a [`Name`] has is one of these.
    said: usize,
    models: HashMap<&'static str, u16>,
    rows: Vec<Row>,
    /// The row of the models that the table does not have.
    any: u16,
}

impl Codebook {
    /// That of a program, made once for as long as the process runs. `names` are in the
    /// order of their places.
    pub(crate) fn of(methods: &'static [Method], names: &'static [&'static str]) -> &'static Self {
        type Program = ((usize, usize), (usize, usize));
        static KNOWN: Mutex<BTreeMap<Program, &'static Codebook>> = Mutex::new(BTreeMap::new());
        let program = (
            (methods.as_ptr().addr(), methods.len()),
            (names.as_ptr().addr(), names.len()),
        );
        let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        known
            .entry(program)
            .or_insert_with(|| Box::leak(Box::new(Self::new(methods, names))))
    }

    fn new(methods: &'static [Method], given: &'static [&'static str]) -> Self {
        let mut names = HashMap::new();
        for (at, name) in given.iter().enumerate() {
            if let Ok(at) = u16::try_from(at) {
                names.insert(*name, at);
            }
        }
        let said = names.len();
        // What nobody names in the source may still be asked for by its text.
        for method in methods {
            let next = u16::try_from(names.len()).unwrap_or(NOWHERE);
            let name = method.name.strip_suffix(GETTER).unwrap_or(method.name);
            if next < NOWHERE {
                names.entry(name).or_insert(next);
            }
        }
        let words = (2 * names.len()).div_ceil(64);
        let mut models = HashMap::new();
        let mut all: Vec<Vec<(usize, u32)>> = Vec::new();
        for (at, method) in methods.iter().enumerate() {
            let next = all.len();
            let row = *models.entry(method.model).or_insert_with(|| {
                all.push(Vec::new());
                u16::try_from(next).unwrap_or(NOWHERE)
            });
            let (name, getter) = match method.name.strip_suffix(GETTER) {
                Some(name) => (name, true),
                None => (method.name, false),
            };
            if let (Some(name), Some(row), Ok(at)) = (
                names.get(name),
                all.get_mut(usize::from(row)),
                u32::try_from(at),
            ) {
                row.push((bit(*name, getter), at));
            }
        }
        let any = models.get(ANY_MODEL).copied().unwrap_or(NOWHERE);
        Self {
            methods,
            names,
            said,
            models,
            rows: all.into_iter().map(|row| Row::new(words, row)).collect(),
            any,
        }
    }

    fn get(&self, records: &Records, name: Name, getter: bool) -> Option<&'static Method> {
        let mut row = records.place.0.get();
        if row == NOWHERE {
            row = self
                .models
                .get(&*records.model)
                .copied()
                .unwrap_or(self.any);
            records.place.0.set(row);
        }
        let mut at = name.at;
        // Without the codebook of the program its places say nothing.
        if usize::from(at) >= self.said {
            at = *self.names.get(name.text)?;
        }
        let row = self.rows.get(usize::from(row))?;
        let method = &self.methods[row.get(bit(at, getter))?];
        debug_assert_eq!(method.name.trim_end_matches(GETTER), name.text);
        Some(method)
    }

    /// What the records do when `name` is called.
    pub(crate) fn method(&self, records: &Records, name: Name) -> Option<&'static Method> {
        self.get(records, name, false)
    }

    /// What reading `name` of the records runs.
    pub(crate) fn getter(&self, records: &Records, name: Name) -> Option<&'static Method> {
        self.get(records, name, true)
    }
}

/// A name has two bits, one for a method and one for a getter.
fn bit(name: u16, getter: bool) -> usize {
    2 * usize::from(name) + usize::from(getter)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::{Args, Ctx, MemoryHost, Value};

    /// By places it is the same method as by texts, for every model and name, whether or
    /// not the codebook has them.
    #[test]
    fn a_method_is_found_by_its_place() {
        let text = |text: String| -> &'static str { text.leak() };
        let models = [ANY_MODEL, "a", "b", "b.c"];
        let names: Vec<_> = (0..150).map(|n| text(format!("m{n}"))).collect();
        let mut methods = Vec::new();
        for (m, model) in models.into_iter().enumerate() {
            for (n, name) in names.iter().enumerate() {
                for (k, name) in [*name, text(format!("{name}{GETTER}"))]
                    .into_iter()
                    .enumerate()
                {
                    if (n * 7 + m * 3 + k) % 5 < 2 {
                        methods.push(Method {
                            model,
                            name,
                            f: |_, _| Ok(Value::None),
                        });
                    }
                }
            }
        }
        methods.sort_by(|a, b| (a.model, a.name).cmp(&(b.model, b.name)));
        let methods: &'static [Method] = methods.leak();
        // Only half of them are said in the source, and one that nobody has.
        let said: Vec<_> = names.iter().copied().step_by(2).chain(["none"]).collect();
        let said: &'static [&'static str] = said.leak();
        let ctx = Ctx::new(Rc::new(MemoryHost::default()), methods, 12).with_names(said);
        let without = Ctx::new(Rc::new(MemoryHost::default()), methods, 12);
        let mut found = 0;
        for model in ["a", "b", "b.c", "not.there"] {
            let Value::Records(records) = Value::records(model, vec![1], Rc::default()) else {
                unreachable!();
            };
            let places = said.iter().enumerate();
            let places = places.map(|(at, text)| Name::new(u16::try_from(at).unwrap(), text));
            for name in places.chain(names.iter().map(|text| Name::from(*text))) {
                let same = |by_place: Option<&'static Method>, by_text: Option<&'static Method>| {
                    let of = |m: Option<&'static Method>| m.map(|m| (m.model, m.name));
                    assert_eq!(of(by_place), of(by_text), "{model} {name:?}");
                    usize::from(by_place.is_some())
                };
                let Value::Records(other) = Value::records(model, vec![1], Rc::default()) else {
                    unreachable!();
                };
                same(
                    without.codebook.method(&other, name),
                    ctx.method(model, &name),
                );
                found += same(
                    ctx.codebook.method(&records, name),
                    ctx.method(model, &name),
                );
                found += same(
                    ctx.codebook.getter(&records, name),
                    ctx.getter(model, &name),
                );
            }
        }
        assert!(found > 300 && found < 1500, "{found}");
        assert!(
            crate::ops::call_method(
                &ctx,
                &Value::records("a", vec![], Rc::default()),
                "m1",
                Args::new()
            )
            .is_ok()
        );
    }
}
