use std::cell::RefCell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use indexmap::IndexMap;

use crate::call::Func;
use crate::class::{self, Class, Instance};
use crate::codebook::Place;
use crate::context::{Manager, Stack};
use crate::date::{Date, DateTime, RelativeDelta};
use crate::domain::Domain;
use crate::iter::{Iter, Part};
use crate::regex::Match;
use crate::settable::{self, Table};
use crate::sql::Sql;

/// A raised Python exception.
#[derive(Debug, Clone)]
pub struct Exc {
    /// The class name (`ValueError`), or the qualified name of an
    /// application exception (`odoo.exceptions.UserError`).
    pub kind: Rc<str>,
    pub message: String,
    /// The generated functions the exception left, innermost first.
    pub trace: Vec<&'static str>,
    /// What a program gave it by name (`exception.context = ...`). It stays
    /// with the exception when it is raised.
    pub given: Rc<RefCell<Given>>,
}

/// Attributes by name, in the order in which they were given.
pub type Given = Vec<(Rc<str>, Value)>;

/// Two exceptions are the same when they say the same, whatever they were given.
impl PartialEq for Exc {
    fn eq(&self, other: &Self) -> bool {
        (&self.kind, &self.message, &self.trace) == (&other.kind, &other.message, &other.trace)
    }
}

impl Eq for Exc {}

/// The kind of [`Exc::not_lowered`].
pub(crate) const NOT_LOWERED: &str = "NotLoweredError";

impl Exc {
    pub fn new(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
            trace: Vec::new(),
            given: Rc::default(),
        }
    }

    pub fn type_error(message: impl Into<String>) -> Self {
        Self::new("TypeError", message)
    }

    /// Reaching something the compiler or this runtime does not implement.
    pub fn not_lowered(what: impl Into<String>) -> Self {
        Self::new(NOT_LOWERED, what)
    }

    #[must_use]
    pub fn at(mut self, frame: &'static str) -> Self {
        self.trace.push(frame);
        self
    }
}

impl fmt::Display for Exc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)?;
        for frame in &self.trace {
            write!(f, "\n  in {frame}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Exc {}

pub type R<T = Value> = Result<T, Exc>;

/// A Python value. Mutable containers are shared, so assignment aliases as in
/// Python.
#[derive(Clone)]
pub enum Value {
    /// A local that has no value yet; reading it is an `UnboundLocalError`.
    Unbound,
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Rc<str>),
    Date(Date),
    /// A `datetime` without a time zone.
    DateTime(Rc<DateTime>),
    /// A `timedelta`, in microseconds.
    Span(i128),
    /// A `relativedelta`.
    Delta(Rc<RelativeDelta>),
    Sql(Rc<Sql>),
    Domain(Rc<Domain>),
    Tuple(Rc<[Value]>),
    List(Rc<RefCell<Vec<Value>>>),
    Dict(Rc<RefCell<Dict>>),
    FrozenDict(Rc<Dict>),
    Set(Rc<RefCell<Set>>),
    FrozenSet(Rc<Set>),
    /// A live view of a dictionary (`d.items()`).
    View(Rc<RefCell<Dict>>, Part),
    Records(Rc<Records>),
    Env(Rc<Env>),
    /// `markupsafe.Markup`: a text that is HTML already.
    Markup(Rc<str>),
    /// The class of a model, as the registry has it by the model's name.
    Model(Rc<str>),
    /// `Model._fields`.
    Fields(Rc<str>, Option<Rc<[Rc<str>]>>),
    /// `Model._fields[name]`: the model and the name.
    Field(Rc<(Rc<str>, Rc<str>)>),
    Func(Func),
    /// A builtin function or type, by its qualified name.
    Builtin(&'static str),
    Iter(Rc<RefCell<Iter>>),
    /// What `object()` returns: equal to itself only.
    Object(Rc<()>),
    /// A context manager.
    Manager(Rc<Manager>),
    /// `contextlib.ExitStack`, once it is entered.
    ExitStack(Stack),
    /// A compiled regular expression.
    Pattern(Rc<str>),
    /// Where one matched.
    Match(Rc<Match>),
    /// What `logging.getLogger` returns.
    Logger,
    Bytes(Rc<[u8]>),
    /// What `hashlib.sha256` returns: the digest.
    Digest(Rc<[u8]>),
    /// Odoo's `StackMap`: dictionaries of which the last one that has a key
    /// answers.
    StackMap(Rc<RefCell<Vec<Value>>>),
    /// A class of the program that is no model.
    Class(&'static Class),
    /// An object of one.
    Instance(Rc<Instance>),
    /// An exception as a value.
    Error(Rc<Exc>),
    /// A class of exceptions: its name, and those of the classes that derive
    /// from it.
    ErrorClass(&'static [&'static str]),
}

/// An Odoo environment.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub su: bool,
    pub context: Rc<Dict>,
    /// The active company, when `with_company` set one.
    pub company: Option<i64>,
    /// The user, when `with_user` set one.
    pub user: Option<i64>,
}

/// A recordset: ids of a model in an environment.
#[derive(Debug, Clone)]
pub struct Records {
    pub model: Rc<str>,
    pub ids: Rc<[i64]>,
    pub env: Rc<Env>,
    /// Where the program has the model.
    pub place: Place,
}

/// A dictionary in insertion order.
#[derive(Debug, Clone, Default)]
pub struct Dict {
    pub map: IndexMap<Key, Value>,
    /// `defaultdict`'s factory.
    pub factory: Option<Value>,
}

impl Dict {
    pub fn get(&self, key: &Value) -> Option<&Value> {
        self.map.get(&Key(key.clone()))
    }

    pub fn insert(&mut self, key: Value, value: Value) -> R<()> {
        self.map.insert(Key::new(key)?, value);
        crate::call::settled(Ok(()))
    }
}

/// A set. It gives its items in the order in which CPython gives them where
/// that is the same on every run, which it is for integers; otherwise in the
/// order in which they were put in.
#[derive(Debug, Clone)]
pub struct Set {
    /// The items. In the order of insertion when there is no table.
    map: IndexMap<Key, ()>,
    /// CPython's table of them, while every item has a hash that is known:
    /// the order of the items is the order of its slots then.
    table: Option<Table>,
}

impl Default for Set {
    fn default() -> Self {
        Self {
            map: IndexMap::default(),
            table: Some(Table::default()),
        }
    }
}

impl Set {
    /// `set(iterable)` of what is no set: one item after the other.
    pub fn collect(values: impl IntoIterator<Item = Value>) -> R<Self> {
        let mut set = Self::default();
        for value in values {
            set.add(Key::new(value)?);
        }
        crate::call::settled(Ok(set))
    }

    /// A display of three or more constants, `{1, 2, 3}`: CPython keeps it as
    /// a `frozenset` and makes each new set from that one.
    pub fn display(values: impl IntoIterator<Item = Value>) -> R<Self> {
        Ok(Self::collect(values)?.copy())
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn contains(&self, value: &Value) -> bool {
        self.map.contains_key(&Key(value.clone()))
    }

    pub fn has(&self, key: &Key) -> bool {
        self.map.contains_key(key)
    }

    /// The items, in the order in which the set gives them.
    pub fn keys(&self) -> impl Iterator<Item = &Key> {
        let (table, map) = match &self.table {
            Some(table) => (Some(table.keys()), None),
            None => (None, Some(self.map.keys())),
        };
        table.into_iter().flatten().chain(map.into_iter().flatten())
    }

    pub fn values(&self) -> impl Iterator<Item = Value> + '_ {
        self.keys().map(|k| k.0.clone())
    }

    /// A set of the items of a table.
    fn of(table: Table) -> Self {
        Self {
            map: table.keys().map(|key| (key.clone(), ())).collect(),
            table: Some(table),
        }
    }

    /// A set without a table, of items in the order they are given in.
    fn unordered<'a>(keys: impl Iterator<Item = &'a Key>) -> Self {
        Self {
            map: keys.map(|key| (key.clone(), ())).collect(),
            table: None,
        }
    }

    /// With an item whose hash differs from run to run there is no order to
    /// follow: the items stay in the order they have and new ones come last.
    fn forget(&mut self) {
        if let Some(table) = self.table.take() {
            self.map = table.keys().map(|key| (key.clone(), ())).collect();
        }
    }

    /// `set.add(key)`.
    pub fn add(&mut self, key: Key) {
        // What is equal to an item that is there adds nothing, whatever it is.
        if self.map.contains_key(&key) {
            return;
        }
        match (&mut self.table, settable::hash_of(&key.0)) {
            (Some(table), Some(hash)) => {
                if table.add(hash, key.clone()) {
                    self.map.insert(key, ());
                }
            }
            _ => {
                self.forget();
                self.map.insert(key, ());
            }
        }
    }

    /// `set.discard(key)`. Whether it was there.
    pub fn discard(&mut self, key: &Key) -> bool {
        let Some(table) = &mut self.table else {
            return self.map.shift_remove(key).is_some();
        };
        // The item that is there is equal to the key and may be another
        // value: it is that one which the table has.
        let Some((stored, ())) = self.map.swap_remove_entry(key) else {
            return false;
        };
        if let Some(hash) = settable::hash_of(&stored.0) {
            table.discard(hash, &stored);
        }
        true
    }

    /// What CPython does after it took items out one by one: a table of
    /// which more than a quarter are removed items is made anew.
    pub fn tidy(&mut self) {
        if let Some(table) = &mut self.table {
            table.tidy();
        }
    }

    /// `set.clear()`.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// `set(other)` and `other.copy()`.
    #[must_use]
    pub fn copy(&self) -> Self {
        Self {
            map: self.map.clone(),
            table: self.table.as_ref().map(Table::copy),
        }
    }

    /// `set.update(other)` for another set.
    pub fn update(&mut self, other: &Self) {
        if let (Some(table), Some(more)) = (&mut self.table, &other.table) {
            table.merge(more);
        } else {
            self.forget();
        }
        let new = other.keys().map(|key| (key.clone(), ()));
        self.map.extend(new);
    }

    /// `set.update(d)` for a dictionary: room for its keys is made at once,
    /// and then they are put in one after the other.
    pub fn update_from_keys(&mut self, keys: Vec<Key>) {
        if let Some(table) = &mut self.table {
            table.expect(keys.len());
        }
        for key in keys {
            self.add(key);
        }
    }

    /// `a | b`.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let mut new = self.copy();
        new.update(other);
        new
    }

    /// `a & b`.
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Self {
        match (&self.table, &other.table) {
            (Some(a), Some(b)) => Self::of(a.intersection(b)),
            _ => {
                // Of the smaller one, as CPython walks it.
                let (walked, asked) = if other.len() > self.len() {
                    (self, other)
                } else {
                    (other, self)
                };
                Self::unordered(walked.keys().filter(|key| asked.has(key)))
            }
        }
    }

    /// `a - b`.
    #[must_use]
    pub fn difference(&self, other: &Self) -> Self {
        match (&self.table, &other.table) {
            (Some(a), Some(b)) => Self::of(a.difference(b)),
            _ => Self::unordered(self.keys().filter(|key| !other.has(key))),
        }
    }

    /// `a -= b`, for another set than `a`.
    pub fn difference_update(&mut self, other: &Self) {
        if let (Some(table), Some(less)) = (&mut self.table, &other.table) {
            table.difference_update(less);
            self.map.retain(|key, ()| !other.has(key));
        } else {
            self.forget();
            self.map.retain(|key, ()| !other.has(key));
        }
    }

    /// `a ^= b`, for another set than `a`.
    pub fn symmetric_difference_update(&mut self, other: &Self) {
        if let (Some(table), Some(more)) = (&mut self.table, &other.table) {
            table.symmetric_difference_update(more);
            for key in other.keys() {
                if self.map.swap_remove(key).is_none() {
                    self.map.insert(key.clone(), ());
                }
            }
            return;
        }
        // Without a table the order of the items is that of the map: what
        // both have goes at once, and what only the other has comes last.
        self.forget();
        let new: Vec<Key> = other.keys().filter(|key| !self.has(key)).cloned().collect();
        self.map.retain(|key, ()| !other.has(key));
        self.map.extend(new.into_iter().map(|key| (key, ())));
    }

    /// `a ^ b`: a copy of `b` that each item of `a` is taken out of, or put
    /// into if it was not there.
    #[must_use]
    pub fn symmetric_difference(&self, other: &Self) -> Self {
        let mut new = other.copy();
        new.symmetric_difference_update(self);
        new
    }
}

/// A hashable value.
#[derive(Debug, Clone)]
pub struct Key(pub Value);

impl Key {
    pub fn new(value: Value) -> R<Self> {
        check_hashable(&value)?;
        Ok(Self(value))
    }
}

fn check_hashable(value: &Value) -> R<()> {
    match value {
        Value::List(_) | Value::Dict(_) | Value::Set(_) | Value::View(..) => Err(Exc::type_error(
            format!("unhashable type: '{}'", value.type_name()),
        )),
        Value::Tuple(items) => items.iter().try_for_each(check_hashable),
        Value::Sql(sql) => sql.params.iter().try_for_each(check_hashable),
        Value::Instance(_) => class::check_hashable(value),
        Value::Domain(domain) => match &**domain {
            Domain::Bool(_) => Ok(()),
            Domain::Leaf(_, _, value) => check_hashable(value),
            Domain::Not(part) => check_hashable(&Value::Domain(Rc::clone(part))),
            Domain::And(parts) | Domain::Or(parts) => parts
                .iter()
                .try_for_each(|part| check_hashable(&Value::Domain(Rc::clone(part)))),
        },
        // `frozendict` hashes what it holds by content, lists included.
        _ => Ok(()),
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.0.py_eq(&other.0)
    }
}

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        number(&self.0).hash(state);
    }
}

/// What [`number`] does not say itself. Values that are equal in Python hash alike: `1`, `1.0` and `True`; two
/// recordsets of the same ids in any order; two frozen dictionaries of the
/// same items in any order.
fn hash_value<H: Hasher>(value: &Value, state: &mut H) {
    match value {
        Value::Float(f) => f.to_bits().hash(state),
        Value::Str(s) | Value::Markup(s) => s.hash(state),
        Value::Date(d) => d.hash(state),
        Value::DateTime(d) => d.hash(state),
        Value::Bytes(b) => b.hash(state),
        Value::Span(n) => n.hash(state),
        Value::Tuple(items) => items.iter().for_each(|v| number(v).hash(state)),
        Value::Records(r) => {
            r.model.hash(state);
            let mut ids = r.ids.to_vec();
            ids.sort_unstable();
            ids.dedup();
            ids.hash(state);
        }
        Value::FrozenDict(d) => d.map.len().hash(state),
        Value::FrozenSet(s) => s.map.len().hash(state),
        Value::Builtin(n) => n.hash(state),
        Value::Field(f) => f.hash(state),
        Value::Object(o) => Rc::as_ptr(o).hash(state),
        Value::Class(c) => c.name.hash(state),
        _ => 0u8.hash(state),
    }
}

/// `hash(value)`: equal for equal values, and otherwise nothing that a program
/// may rely on, as Python's is not.
pub(crate) fn hash_number(value: &Value) -> R<i64> {
    let key = Key::new(value.clone())?;
    crate::call::settled(Ok(number(&key.0)))
}

/// The number that a value hashes as: an integer as itself, and an object as
/// what its `__hash__` gives, so that it can equal another value as a key.
fn number(value: &Value) -> i64 {
    match value {
        Value::Bool(b) => i64::from(*b),
        Value::Int(i) => *i,
        #[expect(
            clippy::cast_possible_truncation,
            reason = "checked: the value is integral and in range"
        )]
        // From -2**63 to below 2**63: every float an `i64` may equal.
        Value::Float(f)
            if f.fract() == 0.0
                && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(f) =>
        {
            *f as i64
        }
        Value::Instance(i) => match i.number.or_else(|| class::hash(value)) {
            Some(n) => n,
            None => Rc::as_ptr(i).addr().cast_signed() as i64,
        },
        value => {
            let mut state = rustc_hash::FxHasher::default();
            hash_value(value, &mut state);
            state.finish().cast_signed()
        }
    }
}

impl Value {
    pub fn str(s: impl Into<Rc<str>>) -> Self {
        Self::Str(s.into())
    }

    pub fn list(items: Vec<Self>) -> Self {
        Self::List(Rc::new(RefCell::new(items)))
    }

    pub fn tuple(items: Vec<Self>) -> Self {
        Self::Tuple(items.into())
    }

    pub fn dict(dict: Dict) -> Self {
        Self::Dict(Rc::new(RefCell::new(dict)))
    }

    pub fn set(set: Set) -> Self {
        Self::Set(Rc::new(RefCell::new(set)))
    }

    pub fn records(model: &str, ids: Vec<i64>, env: Rc<Env>) -> Self {
        Self::Records(Rc::new(Records {
            model: model.into(),
            ids: ids.into(),
            env,
            place: Place::default(),
        }))
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Unbound => "<unbound>",
            Self::None => "NoneType",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "str",
            Self::Markup(_) => "Markup",
            Self::Date(_) => "datetime.date",
            Self::DateTime(_) => "datetime.datetime",
            Self::Bytes(_) => "bytes",
            Self::Digest(_) => "_hashlib.HASH",
            Self::Span(_) => "datetime.timedelta",
            Self::Delta(_) => "relativedelta",
            Self::Sql(_) => "SQL",
            Self::Domain(_) => "Domain",
            Self::Tuple(_) => "tuple",
            Self::List(_) => "list",
            Self::Dict(_) => "dict",
            Self::FrozenDict(_) => "frozendict",
            Self::Set(_) => "set",
            Self::FrozenSet(_) => "frozenset",
            Self::View(..) => "dict_view",
            Self::Records(_) => "Model",
            Self::Env(_) => "Environment",
            Self::Fields(..) => "fields",
            Self::Field(_) => "Field",
            Self::Func(_) => "function",
            Self::Builtin("NotImplemented") => "NotImplementedType",
            Self::Builtin(_) => "builtin_function_or_type",
            Self::Iter(i) => match i.try_borrow().as_deref() {
                Ok(Iter::Map { .. }) => "map",
                Ok(Iter::Filter { .. }) => "filter",
                _ => "iterator",
            },
            Self::Object(_) => "object",
            Self::Manager(m) => match **m {
                Manager::Null(_) => "nullcontext",
                Manager::Suppress(_) => "suppress",
                Manager::Once(_) => "_GeneratorContextManager",
            },
            Self::ExitStack(_) => "ExitStack",
            Self::Pattern(_) => "re.Pattern",
            Self::Match(_) => "re.Match",
            Self::StackMap(_) => "StackMap",
            Self::Logger => "Logger",
            Self::Class(_) | Self::ErrorClass(_) | Self::Model(_) => "type",
            Self::Instance(i) => i.class.short(),
            Self::Error(_) => "Exception",
        }
    }

    pub fn truthy(&self) -> bool {
        match self {
            Self::Unbound | Self::None => false,
            Self::Bool(b) => *b,
            Self::Int(i) => *i != 0,
            Self::Float(f) => *f != 0.0,
            Self::Str(s) | Self::Markup(s) => !s.is_empty(),
            Self::Span(n) => *n != 0,
            Self::Delta(r) => r.truthy(),
            Self::Sql(s) => !s.code.is_empty(),
            Self::Domain(d) => !d.is_true(),
            Self::Tuple(t) => !t.is_empty(),
            Self::List(l) => !l.borrow().is_empty(),
            Self::Dict(d) | Self::View(d, _) => !d.borrow().map.is_empty(),
            Self::FrozenDict(d) => !d.map.is_empty(),
            Self::Set(s) => !s.borrow().map.is_empty(),
            Self::FrozenSet(s) => !s.map.is_empty(),
            Self::Records(r) => !r.ids.is_empty(),
            Self::Bytes(b) => !b.is_empty(),
            Self::Date(_)
            | Self::DateTime(_)
            | Self::Digest(_)
            | Self::Env(_)
            | Self::Fields(..)
            | Self::Field(_)
            | Self::Func(_)
            | Self::Builtin(_)
            | Self::Iter(_)
            | Self::Object(_)
            | Self::Manager(_)
            | Self::ExitStack(_)
            | Self::Pattern(_)
            | Self::Match(_)
            | Self::Class(_)
            | Self::Model(_)
            | Self::Error(_)
            | Self::ErrorClass(_)
            | Self::Logger => true,
            Self::Instance(_) => class::truthy(self),
            Self::StackMap(maps) => maps.borrow().iter().any(Self::truthy),
        }
    }

    /// `==` as whoever holds the values asks it: a list, a set or a dictionary
    /// finds an object by itself before it asks its `__eq__`. Values of
    /// unrelated types are unequal, never an error.
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "an exact comparison of an integer with a float"
    )]
    pub fn py_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Instance(_), _) | (_, Self::Instance(_)) => {
                crate::ops::is(self, other) || class::equal(self, other, false)
            }
            (Self::Class(a), Self::Class(b)) => a.name == b.name,
            (Self::Error(a), Self::Error(b)) => Rc::ptr_eq(a, b),
            (Self::ErrorClass(a), Self::ErrorClass(b)) => a.first() == b.first(),
            (Self::None, Self::None) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Bool(a), Self::Int(b)) | (Self::Int(b), Self::Bool(a)) => i64::from(*a) == *b,
            (Self::Bool(a), Self::Float(b)) | (Self::Float(b), Self::Bool(a)) => {
                f64::from(u8::from(*a)) == *b
            }
            (Self::Int(a), Self::Float(b)) | (Self::Float(b), Self::Int(a)) => {
                *a as f64 == *b && (*a as f64) as i128 == i128::from(*a)
            }
            (Self::Str(a) | Self::Markup(a), Self::Str(b) | Self::Markup(b)) => a == b,
            (Self::Date(a), Self::Date(b)) => a == b,
            (Self::DateTime(a), Self::DateTime(b)) => a == b,
            (Self::Bytes(a), Self::Bytes(b)) => a == b,
            (Self::Digest(a), Self::Digest(b)) => Rc::ptr_eq(a, b),
            (Self::Pattern(a), Self::Pattern(b)) => a == b,
            (Self::Manager(a), Self::Manager(b)) => Rc::ptr_eq(a, b),
            (Self::ExitStack(a), Self::ExitStack(b)) => Rc::ptr_eq(a, b),
            (Self::Match(a), Self::Match(b)) => Rc::ptr_eq(a, b),
            (Self::StackMap(a), Self::StackMap(b)) => Rc::ptr_eq(a, b),
            (Self::Logger, Self::Logger) => true,
            (Self::Span(a), Self::Span(b)) => a == b,
            (Self::Delta(a), Self::Delta(b)) => a == b,
            (Self::Sql(a), Self::Sql(b)) => {
                Rc::ptr_eq(a, b) || a.code == b.code && eq_all(&a.params, &b.params)
            }
            (Self::Domain(a), Self::Domain(b)) => a.same(b),
            (Self::Tuple(a), Self::Tuple(b)) => eq_all(a, b),
            (Self::List(a), Self::List(b)) => Rc::ptr_eq(a, b) || list_eq(a, b),
            (Self::Dict(_) | Self::FrozenDict(_), Self::Dict(_) | Self::FrozenDict(_)) => {
                let same =
                    matches!((self, other), (Self::Dict(a), Self::Dict(b)) if Rc::ptr_eq(a, b));
                same || dict_eq(self, other)
            }
            (Self::Set(_) | Self::FrozenSet(_), Self::Set(_) | Self::FrozenSet(_)) => self
                .with_set(|a| other.with_set(|b| a.len() == b.len() && a.keys().all(|k| b.has(k)))),
            (Self::Records(a), Self::Records(b)) => {
                a.model == b.model
                    && a.ids.iter().all(|i| b.ids.contains(i))
                    && b.ids.iter().all(|i| a.ids.contains(i))
            }
            (Self::Builtin(a), Self::Builtin(b)) => a == b,
            (Self::Field(a), Self::Field(b)) => a == b,
            (Self::Func(a), Self::Func(b)) => Rc::ptr_eq(&a.f, &b.f),
            // Odoo keeps one environment per user, context and mode.
            (Self::Env(a), Self::Env(b)) => {
                Rc::ptr_eq(a, b)
                    || (a.su == b.su && a.company == b.company && frozen_eq(&a.context, &b.context))
            }
            (Self::Iter(a), Self::Iter(b)) => Rc::ptr_eq(a, b),
            (Self::Object(a), Self::Object(b)) => Rc::ptr_eq(a, b),
            (Self::Fields(a, _), Self::Fields(b, _)) => a == b,
            (Self::Model(a), Self::Model(b)) => a == b,
            // Keys and items compare as sets. `d.values()` is a new object each
            // time and equals no other.
            (Self::View(_, Part::Keys | Part::Items), _)
            | (_, Self::View(_, Part::Keys | Part::Items)) => {
                match (self.elements(), other.elements()) {
                    (Some(a), Some(b)) => {
                        a.len() == b.len() && a.iter().all(|x| b.iter().any(|y| x.py_eq(y)))
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// The elements of what compares as a set.
    fn elements(&self) -> Option<Vec<Self>> {
        match self {
            Self::View(d, Part::Keys) => Some(d.borrow().map.keys().map(|k| k.0.clone()).collect()),
            Self::View(d, Part::Items) => Some(
                d.borrow()
                    .map
                    .iter()
                    .map(|(k, v)| Self::tuple(vec![k.0.clone(), v.clone()]))
                    .collect(),
            ),
            Self::Set(_) | Self::FrozenSet(_) => Some(self.with_set(|s| s.values().collect())),
            _ => None,
        }
    }

    /// Run `f` on the dictionary of a `dict` or `frozendict`; an empty one for
    /// anything else.
    pub fn with_dict<T>(&self, f: impl FnOnce(&Dict) -> T) -> T {
        match self {
            Self::Dict(d) => f(&d.borrow()),
            Self::FrozenDict(d) => f(d),
            _ => f(&Dict::default()),
        }
    }

    pub(crate) fn with_set<T>(&self, f: impl FnOnce(&Set) -> T) -> T {
        match self {
            Self::Set(s) => f(&s.borrow()),
            Self::FrozenSet(s) => f(s),
            _ => f(&Set::default()),
        }
    }
}

/// Two lists item by item as they are at that time: an object in one may change
/// it when it is compared.
fn list_eq(a: &RefCell<Vec<Value>>, b: &RefCell<Vec<Value>>) -> bool {
    let lengths = || a.borrow().len() == b.borrow().len();
    let item = |list: &RefCell<Vec<Value>>, at: usize| list.borrow().get(at).cloned();
    if !lengths() {
        return false;
    }
    let mut at = 0;
    while let (Some(x), Some(y)) = (item(a, at), item(b, at)) {
        if !x.py_eq(&y) {
            return false;
        }
        at += 1;
    }
    lengths()
}

fn eq_all(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.py_eq(y))
}

/// Two dictionaries that nothing changes.
fn frozen_eq(a: &Dict, b: &Dict) -> bool {
    a.map.len() == b.map.len()
        && a.map
            .iter()
            .all(|(k, v)| b.map.get(k).is_some_and(|w| v.py_eq(w)))
}

/// Two dictionaries by what they hold at that time. Neither is borrowed while
/// two values are compared: an object in one may change it then.
fn dict_eq(a: &Value, b: &Value) -> bool {
    let length = |of: &Value| of.with_dict(|d| d.map.len());
    if length(a) != length(b) {
        return false;
    }
    let items: Vec<_> =
        a.with_dict(|a| a.map.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    items.into_iter().all(|(key, value)| {
        let other = b.with_dict(|b| b.map.get(&key).cloned());
        // The same object is equal to itself, whatever it says.
        other.is_some_and(|other| crate::ops::is(&value, &other) || value.py_eq(&other))
    })
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::format::repr(self))
    }
}
