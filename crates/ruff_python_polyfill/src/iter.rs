//! Iteration. A list and a dictionary are iterated live, as in Python: a list
//! that grows during the loop yields the new items, and a dictionary that
//! changes size raises.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use crate::call::{Args, Ctx, call};
use crate::value::{Dict, Exc, R, Value};

/// What a dictionary view shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Keys,
    Values,
    Items,
}

pub enum Iter {
    Done,
    List(Rc<RefCell<Vec<Value>>>, usize),
    /// A reversed list, with the number of items still to come.
    Reversed(Rc<RefCell<Vec<Value>>>, usize),
    Dict {
        dict: Rc<RefCell<Dict>>,
        part: Part,
        at: usize,
        len: usize,
    },
    Fixed(std::vec::IntoIter<Value>),
    /// One of several that go over the same items, each at its own place.
    Tee {
        items: Rc<Pulled>,
        at: Later,
    },
    /// So many items at most.
    First(Rc<RefCell<Iter>>, usize),
    /// The same value so many times, or without an end.
    Repeat(Value, Option<i64>),
    /// The next number, unless it leaves 64 bits, and how far it is to the one after.
    Count(Option<i64>, i64),
    /// With the next index, unless it leaves 64 bits.
    Enumerate(Box<Iter>, Option<i64>),
    Zip {
        parts: Vec<Iter>,
        strict: bool,
    },
    /// Goes on until every part has ended, which is `None` from then on.
    ZipLongest {
        parts: Vec<Option<Iter>>,
        fill: Value,
    },
    /// Calls `f` when an item is asked for, not before.
    Map {
        ctx: Ctx,
        f: Value,
        parts: Vec<Rc<RefCell<Iter>>>,
    },
    /// Asks `f`, or the item itself for `None`, when an item is asked for.
    Filter {
        ctx: Ctx,
        f: Value,
        items: Rc<RefCell<Iter>>,
    },
    /// The items of each iterable that `outer` gives, one after another. An
    /// iterable is asked for when the one before it has ended.
    Chain {
        outer: Box<Iter>,
        now: Option<Box<Iter>>,
    },
    Shared(Rc<RefCell<Iter>>),
    /// An object with `__next__`.
    Object(Value),
    /// A generator function that is run up to its next item.
    Lazy(crate::lazy::Generator),
}

/// What the parts of a `tee` go over.
pub struct Pulled {
    items: Rc<RefCell<Iter>>,
    /// Whether one of them is asking for the next item.
    busy: Cell<bool>,
}

impl Pulled {
    pub(crate) fn new(items: Rc<RefCell<Iter>>) -> Self {
        let busy = Cell::new(false);
        Self { items, busy }
    }

    fn pull(&self) -> R<Option<Value>> {
        if self.busy.replace(true) {
            return Err(Exc::new("RuntimeError", "cannot re-enter the tee iterator"));
        }
        let item = Iter::Shared(Rc::clone(&self.items)).next();
        self.busy.set(false);
        item
    }
}

/// The item at a place and the place after it, once somebody was there. What
/// every part has passed is gone.
#[derive(Clone, Default)]
pub struct Later(Rc<RefCell<Option<(Value, Later)>>>);

impl Drop for Later {
    fn drop(&mut self) {
        // One after the other: each in the one before would be a deep call.
        let mut next = Rc::get_mut(&mut self.0).and_then(|own| own.get_mut().take());
        while let Some((_, mut after)) = next {
            next = Rc::get_mut(&mut after.0).and_then(|own| own.get_mut().take());
        }
    }
}

fn entry(dict: &Dict, part: Part, at: usize) -> Option<Value> {
    let (key, value) = dict.map.get_index(at)?;
    Some(match part {
        Part::Keys => key.0.clone(),
        Part::Values => value.clone(),
        Part::Items => Value::tuple(vec![key.0.clone(), value.clone()]),
    })
}

/// The next item of each iterable, or nothing when one has no more.
fn arguments(parts: &[Rc<RefCell<Iter>>]) -> R<Option<Args>> {
    let mut args = Args::new();
    for part in parts {
        match Iter::Shared(Rc::clone(part)).next()? {
            Some(item) => args = args.pos(item),
            None => return Ok(None),
        }
    }
    Ok(Some(args))
}

/// What `f` makes of them. `StopIteration` ends the loop that asked, not the
/// iterator.
fn answer(ctx: &Ctx, f: &Value, args: Args) -> R<Option<Value>> {
    match call(ctx, f, args) {
        Err(e) if &*e.kind == "StopIteration" => Ok(None),
        done => done.map(Some),
    }
}

/// The next item of a map.
fn mapped(ctx: &Ctx, f: &Value, parts: &[Rc<RefCell<Iter>>]) -> R<Option<Value>> {
    match arguments(parts)? {
        Some(args) => answer(ctx, f, args),
        None => Ok(None),
    }
}

/// The next item of a filter. Without a function an item answers for itself.
fn filtered(ctx: &Ctx, f: &Value, items: &Rc<RefCell<Iter>>) -> R<Option<Value>> {
    while let Some(item) = Iter::Shared(Rc::clone(items)).next()? {
        let keeps = match f {
            Value::None => item.truthy(),
            f => match answer(ctx, f, Args::new().pos(item.clone()))? {
                Some(keeps) => keeps.truthy(),
                None => return Ok(None),
            },
        };
        if keeps {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

impl Iter {
    #[expect(clippy::should_implement_trait, reason = "fallible")]
    pub fn next(&mut self) -> R<Option<Value>> {
        Ok(match self {
            // Once at its end an iterator stays there, also when the container
            // grows again.
            Self::Done => None,
            Self::List(list, at) => {
                let item = list.borrow().get(*at).cloned();
                *at += 1;
                self.or_done(item)
            }
            Self::Reversed(list, left) => {
                let item = left.checked_sub(1).and_then(|at| {
                    *left = at;
                    list.borrow().get(at).cloned()
                });
                self.or_done(item)
            }
            Self::Dict {
                dict,
                part,
                at,
                len,
            } => {
                let dict = dict.borrow();
                if dict.map.len() != *len {
                    return Err(Exc::new(
                        "RuntimeError",
                        "dictionary changed size during iteration",
                    ));
                }
                *at += 1;
                let item = entry(&dict, *part, *at - 1);
                drop(dict);
                self.or_done(item)
            }
            Self::Fixed(items) => items.next(),
            Self::Tee { items, at } => {
                let known = at.0.borrow().clone();
                let (item, after) = match known {
                    Some(known) => known,
                    None => match items.pull()? {
                        Some(item) => at.0.borrow_mut().insert((item, Later::default())).clone(),
                        None => return Ok(None),
                    },
                };
                *at = after;
                Some(item)
            }
            Self::First(_, 0) => None,
            Self::First(items, left) => {
                *left -= 1;
                let item = Self::Shared(Rc::clone(items)).next();
                if item.is_err() {
                    *self = Self::Done;
                }
                self.or_done(item?)
            }
            Self::Repeat(value, None) => Some(value.clone()),
            Self::Repeat(value, Some(left)) => (*left > 0).then(|| {
                *left -= 1;
                value.clone()
            }),
            Self::Count(n, step) => {
                let Some(at) = *n else {
                    return Err(Exc::not_lowered("an integer beyond 64 bits"));
                };
                *n = at.checked_add(*step);
                Some(Value::Int(at))
            }
            Self::Enumerate(inner, n) => match inner.next()? {
                Some(item) => {
                    let Some(at) = *n else {
                        return Err(Exc::not_lowered("an integer beyond 64 bits"));
                    };
                    *n = at.checked_add(1);
                    Some(Value::tuple(vec![Value::Int(at), item]))
                }
                None => None,
            },
            Self::ZipLongest { parts, fill } => {
                let mut row = Vec::with_capacity(parts.len());
                for part in parts.iter_mut() {
                    let item = part.as_mut().map(Self::next).transpose()?.flatten();
                    if item.is_none() {
                        *part = None;
                    }
                    row.push(item.unwrap_or_else(|| fill.clone()));
                }
                let any = parts.iter().any(Option::is_some);
                any.then(|| Value::tuple(row))
            }
            Self::Zip { parts, strict } => {
                let mut row = Vec::with_capacity(parts.len());
                for i in 0..parts.len() {
                    match parts[i].next()? {
                        Some(item) => row.push(item),
                        None if !*strict => return Ok(None),
                        None => {
                            // Every other iterable must end here too.
                            let uneven = i > 0
                                || parts[i + 1..]
                                    .iter_mut()
                                    .map(Self::next)
                                    .collect::<R<Vec<_>>>()?
                                    .iter()
                                    .any(Option::is_some);
                            if uneven {
                                return Err(Exc::new(
                                    "ValueError",
                                    "zip() arguments differ in length",
                                ));
                            }
                            return Ok(None);
                        }
                    }
                }
                (!row.is_empty()).then(|| Value::tuple(row))
            }
            Self::Object(object) => match crate::class::special(object, "__next__", &[]) {
                Err(e) if &*e.kind == "StopIteration" => None,
                given => given?,
            },
            Self::Lazy(generator) => generator.next()?,
            Self::Map { ctx, f, parts } => mapped(ctx, f, parts)?,
            Self::Filter { ctx, f, items } => filtered(ctx, f, items)?,
            Self::Chain { outer, now } => loop {
                if let Some(inner) = now {
                    if let Some(item) = inner.next()? {
                        break Some(item);
                    }
                    *now = None;
                }
                // Once the outer one has ended or failed, or gave what is no
                // iterable, the chain stays at its end.
                let inner = match outer.next() {
                    Ok(Some(next)) => iter(&next),
                    Ok(None) => {
                        *self = Self::Done;
                        break None;
                    }
                    Err(e) => Err(e),
                };
                match inner {
                    Ok(inner) => *now = Some(Box::new(inner)),
                    Err(e) => {
                        *self = Self::Done;
                        return Err(e);
                    }
                }
            },
            Self::Shared(inner) => {
                let again = |_| Exc::not_lowered("an iterator that is advanced while it advances");
                // The functions behind a map or a filter may ask the same one
                // for more, so it is not borrowed while they run.
                let object = match &*inner.try_borrow().map_err(|_| {
                    Exc::not_lowered("an iterator that is advanced while it advances")
                })? {
                    Self::Object(object) => Some(object.clone()),
                    _ => None,
                };
                if let Some(object) = object {
                    return Self::Object(object).next();
                }
                let (ctx, f, from, maps) = match &mut *inner.try_borrow_mut().map_err(again)? {
                    Self::Map { ctx, f, parts } => (ctx.clone(), f.clone(), parts.clone(), true),
                    Self::Filter { ctx, f, items } => {
                        (ctx.clone(), f.clone(), vec![Rc::clone(items)], false)
                    }
                    other => return other.next(),
                };
                return if maps {
                    mapped(&ctx, &f, &from)
                } else {
                    filtered(&ctx, &f, &from[0])
                };
            }
        })
    }

    fn or_done(&mut self, item: Option<Value>) -> Option<Value> {
        if item.is_none() {
            *self = Self::Done;
        }
        item
    }

    pub fn collect(mut self) -> R<Vec<Value>> {
        if matches!(self, Self::Repeat(_, None)) {
            return Err(Exc::not_lowered("all items of what has no end"));
        }
        let mut out = Vec::new();
        while let Some(item) = self.next()? {
            out.push(item);
        }
        Ok(out)
    }

    /// The iterator as one that several may advance.
    pub(crate) fn into_shared(self) -> Rc<RefCell<Self>> {
        match self {
            Self::Shared(inner) => inner,
            own => Rc::new(RefCell::new(own)),
        }
    }

    pub(crate) fn into_value(self) -> Value {
        Value::Iter(self.into_shared())
    }
}

/// The result of a generator function whose items were computed up front.
pub fn generator(items: Vec<Value>) -> Value {
    Iter::Fixed(items.into_iter()).into_value()
}

/// Whether a generator that is not at its end is in `value`, or in what that
/// holds, attributes of objects included.
pub(crate) fn goes_on(value: &Value) -> bool {
    fn within(items: &Iter) -> bool {
        match items {
            Iter::Lazy(generator) => generator.goes_on(),
            Iter::First(items, _) => within(&items.borrow()),
            Iter::Enumerate(items, _) => within(items),
            Iter::Zip { parts, .. } => parts.iter().any(within),
            Iter::ZipLongest { parts, .. } => parts.iter().flatten().any(within),
            Iter::Map { parts, .. } => parts.iter().any(|part| within(&part.borrow())),
            Iter::Filter { items, .. } => within(&items.borrow()),
            _ => false,
        }
    }
    let mut open = vec![value.clone()];
    // What holds itself, or is held several times, is looked at once.
    let mut seen = HashSet::new();
    while let Some(value) = open.pop() {
        match &value {
            Value::Iter(items) if within(&items.borrow()) => return true,
            Value::Tuple(items) if seen.insert(Rc::as_ptr(items).cast::<()>()) => {
                open.extend(items.iter().cloned());
            }
            Value::List(items) if seen.insert(Rc::as_ptr(items).cast()) => {
                open.extend(items.borrow().iter().cloned());
            }
            Value::Dict(items) if seen.insert(Rc::as_ptr(items).cast()) => {
                open.extend(items.borrow().map.values().cloned());
            }
            Value::Instance(object) if seen.insert(Rc::as_ptr(object).cast()) => {
                open.extend(object.attrs.borrow().values().cloned());
            }
            _ => {}
        }
    }
    false
}

/// Whether [`iter`] takes a value; `false` also where only trying would tell.
pub(crate) fn is_iterable(value: &Value) -> bool {
    matches!(
        value,
        Value::List(_)
            | Value::Tuple(_)
            | Value::Dict(_)
            | Value::View(..)
            | Value::FrozenDict(_)
            | Value::Set(_)
            | Value::FrozenSet(_)
            | Value::Str(_)
            | Value::Bytes(_)
            | Value::Records(_)
            | Value::Iter(_)
    )
}

/// `iter(value)`.
pub fn iter(value: &Value) -> R<Iter> {
    let dict = |dict: &Rc<RefCell<Dict>>, part| Iter::Dict {
        dict: Rc::clone(dict),
        part,
        at: 0,
        len: dict.borrow().map.len(),
    };
    Ok(match value {
        Value::List(l) => Iter::List(Rc::clone(l), 0),
        Value::Tuple(t) => Iter::Fixed(Vec::from(&**t).into_iter()),
        Value::Domain(d) => Iter::Fixed(d.items().into_iter()),
        Value::Dict(d) => dict(d, Part::Keys),
        Value::View(d, part) => dict(d, *part),
        Value::FrozenDict(d) => Iter::Fixed(
            d.map
                .keys()
                .map(|k| k.0.clone())
                .collect::<Vec<_>>()
                .into_iter(),
        ),
        Value::Set(_) | Value::FrozenSet(_) => Iter::Fixed(
            value
                .with_set(|s| s.values().collect::<Vec<_>>())
                .into_iter(),
        ),
        Value::Fields(model, names) => {
            let names = names
                .as_ref()
                .ok_or_else(|| Exc::not_lowered(format!("the fields of {model}")))?;
            let names = names.iter().cloned().map(Value::Str);
            Iter::Fixed(names.collect::<Vec<_>>().into_iter())
        }
        Value::Str(s) => Iter::Fixed(
            s.chars()
                .map(|c| Value::str(c.to_string()))
                .collect::<Vec<_>>()
                .into_iter(),
        ),
        Value::Bytes(b) => Iter::Fixed(
            b.iter()
                .map(|byte| Value::Int(i64::from(*byte)))
                .collect::<Vec<_>>()
                .into_iter(),
        ),
        Value::Records(r) => Iter::Fixed(crate::recordset::singles(r).into_iter()),
        Value::Iter(i) => Iter::Shared(Rc::clone(i)),
        Value::Instance(_) if let Some(items) = crate::class::iter(value)? => items,
        other => {
            return Err(Exc::type_error(format!(
                "'{}' object is not iterable",
                other.type_name()
            )));
        }
    })
}

/// `reversed(value)`.
pub(crate) fn reversed(value: &Value) -> R<Iter> {
    match value {
        Value::Instance(_)
            if let Some(items) = crate::class::special(value, "__reversed__", &[])? =>
        {
            iter(&items)
        }
        Value::List(l) => Ok(Iter::Reversed(Rc::clone(l), l.borrow().len())),
        Value::Tuple(_) | Value::Records(_) | Value::Str(_) | Value::Dict(_) | Value::View(..) => {
            let mut items = iter(value)?.collect()?;
            items.reverse();
            Ok(Iter::Fixed(items.into_iter()))
        }
        other => Err(Exc::type_error(format!(
            "'{}' object is not reversible",
            other.type_name()
        ))),
    }
}
