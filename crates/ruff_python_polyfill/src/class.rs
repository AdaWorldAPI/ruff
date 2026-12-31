//! Classes of the program that are no models: compiled from their source, with
//! the lookup, the construction and the special methods that Python gives them.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};
use std::sync::{Mutex, PoisonError};

use indexmap::IndexMap;

use crate::call::{Args, Ctx, Results, bound, call, func};
use crate::codebook::Codebook;
use crate::host::Host;
use crate::value::{Exc, R, Value};

/// How a member of a class is bound when it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bind {
    /// To the object.
    Method,
    /// To nothing: `staticmethod`, and `__new__`.
    Static,
    /// To the class: `classmethod`.
    Class,
    /// Reading it calls it: `property`.
    Property,
    /// Assigning to the property of this name calls it.
    Setter,
    /// Reading it calls it with the class.
    ClassProperty,
    /// Reading it calls it once: `functools.cached_property`.
    Cached,
    /// A class attribute.
    Value,
}

/// A member of a class, compiled.
pub struct Member {
    pub name: &'static str,
    pub bind: Bind,
    pub f: fn(&Ctx, Args) -> R,
}

/// What a class is made of besides classes of the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Root {
    Object,
    Enum,
    IntEnum,
    /// `dict`: an object of the class is a dictionary too.
    Dict,
    /// `float`: an object of the class is a number too.
    Float,
    /// `typing.NamedTuple`: an object of the class is a tuple of what its fields
    /// have.
    NamedTuple,
    /// A class that the source does not define.
    Unknown,
}

/// Where an object of a class that derives from `dict` keeps what a dictionary
/// has. No attribute of a program has this name.
const ITEMS: &str = "<dict>";

/// The dictionary that `object` is, when its class derives from `dict`.
fn items_of(object: &Value) -> R<Value> {
    if let Value::Instance(i) = object
        && let Some(items) = i.attrs.borrow().get(ITEMS)
    {
        return Ok(items.clone());
    }
    Err(Exc::type_error("a dictionary is needed"))
}

/// The class of a line that has the fields of a `NamedTuple`, which only one has.
fn with_fields(ctx: &Ctx, class: &'static Class) -> R<&'static Class> {
    for of in class.mro {
        let of = named_class(ctx, of)?;
        if !of.items.is_empty() {
            return Ok(of);
        }
    }
    Ok(class)
}

fn fields_of(ctx: &Ctx, class: &'static Class) -> R<&'static [&'static str]> {
    Ok(with_fields(ctx, class)?.items)
}

/// Whether the class of an object, or one that it derives from, has `name` in its
/// own source.
pub(crate) fn defines(value: &Value, name: &str) -> R<bool> {
    let Value::Instance(i) = value else {
        return Ok(false);
    };
    let ctx = i.ctx()?;
    for of in i.class.mro {
        let of = named_class(&ctx, of)?;
        if of.members.iter().any(|m| m.name == name) || of.missing.contains(&name) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The tuple that `value` is, when it is an object of a `NamedTuple`.
pub(crate) fn as_tuple(value: &Value) -> R<Option<Value>> {
    let Value::Instance(i) = value else {
        return Ok(None);
    };
    if i.class.root != Root::NamedTuple {
        return Ok(None);
    }
    let attrs = i.attrs.borrow();
    let fields = fields_of(&i.ctx()?, i.class)?.iter();
    let values = fields.map(|name| {
        let value = attrs.get(*name).cloned();
        value.ok_or_else(|| Exc::not_lowered(format!("{}.{name}", i.class.name)))
    });
    values.collect::<R<_>>().map(Value::tuple).map(Some)
}

/// Both operands with an object of a `NamedTuple` as the tuple that it is;
/// `None` when neither is one.
pub(crate) fn as_tuples(a: &Value, b: &Value) -> R<Option<(Value, Value)>> {
    Ok(match (as_tuple(a)?, as_tuple(b)?) {
        (None, None) => None,
        (x, y) => Some((
            x.unwrap_or_else(|| a.clone()),
            y.unwrap_or_else(|| b.clone()),
        )),
    })
}

/// An object of a `NamedTuple` from what its class is called with.
fn named_tuple(ctx: &Ctx, class: &'static Class, args: Args) -> R {
    if find(ctx, class, "__new__", None, false)?.is_some() {
        let what = format!("{}.__new__", class.name);
        return Err(Exc::not_lowered(what));
    }
    let init = find(ctx, class, "__init__", None, false)?;
    let given = init.map(|_| args.clone());
    let mut p = crate::Params::new("__new__", args);
    let made = Instance::new(ctx, class, None);
    let mut lacking = Vec::new();
    // What a class that derives from it says of a field is no default.
    let of = with_fields(ctx, class)?;
    for name in of.items {
        let default = of.members.iter().find(|m| m.name == *name);
        let value = match (p.optional(name)?, default) {
            (Some(value), _) => value,
            (None, Some(member)) => (member.f)(ctx, Args::new())?,
            (None, None) => {
                lacking.push(format!("'{name}'"));
                continue;
            }
        };
        made.attrs.borrow_mut().insert((*name).into(), value);
    }
    p.finish()?;
    if let Some((last, before)) = lacking.split_last() {
        let names = match before {
            [] => last.clone(),
            [one] => format!("{one} and {last}"),
            many => format!("{}, and {last}", many.join(", ")),
        };
        let plural = if before.is_empty() { "" } else { "s" };
        return Err(Exc::type_error(format!(
            "{}.__new__() missing {} required positional argument{plural}: {names}",
            class.short(),
            lacking.len()
        )));
    }
    let made = Value::Instance(made);
    if let (Some(init), Some(mut args)) = (init, given) {
        args.pos.insert(0, made.clone());
        (init.f)(ctx, args)?;
    }
    Ok(made)
}

/// What `NamedTuple` gives a class: each is the same of the tuple that the
/// object is. The rest of what a tuple has is refused by [`find`].
fn of_named_tuple(name: &str) -> Option<&'static Member> {
    fn tuple(args: &Args) -> R {
        let object = args.pos.first().map(as_tuple).transpose()?.flatten();
        object.ok_or_else(|| Exc::type_error("a method of a tuple needs one"))
    }
    fn other(args: &Args) -> R<&Value> {
        let other = args.pos.get(1);
        other.ok_or_else(|| Exc::type_error("expected 1 argument, got 0"))
    }
    macro_rules! member {
        ($name:literal, $f:expr) => {
            Member {
                name: $name,
                bind: Bind::Method,
                f: $f,
            }
        };
    }
    static MEMBERS: &[Member] = &[
        member!("__iter__", |_, args| {
            crate::iter(&tuple(&args)?).map(crate::Iter::into_value)
        }),
        member!("__len__", |ctx, args| {
            crate::builtins::call(ctx, "len", Args::new().pos(tuple(&args)?))
        }),
        member!("__getitem__", |ctx, args| {
            crate::ops::getitem(ctx, &tuple(&args)?, other(&args)?)
        }),
        member!("__contains__", |ctx, args| {
            crate::ops::contains(ctx, &tuple(&args)?, other(&args)?).map(Value::Bool)
        }),
        member!("__eq__", |_, args| {
            let (this, other) = (tuple(&args)?, other(&args)?);
            match as_tuple(other)?.unwrap_or_else(|| other.clone()) {
                other @ Value::Tuple(_) => crate::ops::eq(&this, &other).map(Value::Bool),
                _ => Ok(Value::Builtin("NotImplemented")),
            }
        }),
        member!("__repr__", |_, args| {
            tuple(&args)?;
            let Some(Value::Instance(i)) = args.pos.first() else {
                return Err(Exc::type_error("a method of a tuple needs one"));
            };
            let attrs = i.attrs.borrow();
            let mut shown = Vec::new();
            for name in fields_of(&i.ctx()?, i.class)? {
                let value = attrs.get(*name).map(crate::format::repr);
                shown.push(format!("{name}={}", value.unwrap_or_default()));
            }
            Ok(Value::str(format!(
                "{}({})",
                i.class.short(),
                shown.join(", ")
            )))
        }),
    ];
    MEMBERS.iter().find(|m| m.name == name)
}

/// What a tuple of names has besides, and nobody has asked for.
const REFUSED: &[&str] = &[
    "__add__",
    "__mul__",
    "__rmul__",
    "__reversed__",
    "__hash__",
    "__new__",
    "__init__",
    "_asdict",
    "_field_defaults",
    "_fields",
    "_make",
    "_replace",
    "count",
    "index",
];

/// What `dict` gives a class that derives from it: each is the same of the
/// dictionary that the object is.
fn of_dict(name: &str) -> Option<&'static Member> {
    fn rest(mut args: Args) -> R<(Value, Args)> {
        if args.pos.is_empty() {
            return Err(Exc::type_error("a method of dict needs an object"));
        }
        let object = args.pos.remove(0);
        Ok((items_of(&object)?, args))
    }
    macro_rules! method {
        ($name:literal) => {
            Member {
                name: $name,
                bind: Bind::Method,
                f: |ctx, args| {
                    let (items, args) = rest(args)?;
                    crate::methods::call(ctx, &items, $name, args)
                },
            }
        };
    }
    macro_rules! special {
        ($name:literal, $takes:literal, $with:expr) => {
            Member {
                name: $name,
                bind: Bind::Method,
                f: |ctx, mut args| {
                    if args.pos.is_empty() {
                        return Err(Exc::type_error("a method of dict needs an object"));
                    }
                    let object = args.pos.remove(0);
                    let items = items_of(&object)?;
                    if !args.kw.is_empty() {
                        return Err(Exc::type_error(concat!(
                            "wrapper ",
                            $name,
                            "() takes no keyword arguments"
                        )));
                    }
                    if args.pos.len() != $takes {
                        let plural = if $takes == 1 { "" } else { "s" };
                        return Err(Exc::type_error(format!(
                            "expected {} argument{plural}, got {}",
                            $takes,
                            args.pos.len()
                        )));
                    }
                    let with: fn(&Ctx, &Value, &Value, &[Value]) -> R = $with;
                    with(ctx, &object, &items, &args.pos)
                },
            }
        };
    }
    static MEMBERS: &[Member] = &[
        Member {
            name: "__init__",
            bind: Bind::Method,
            f: |ctx, mut args| {
                if args.pos.is_empty() {
                    return Err(Exc::type_error("dict.__init__ needs an object"));
                }
                let object = args.pos.remove(0);
                let Value::Instance(i) = &object else {
                    return Err(Exc::type_error("dict.__init__ needs an object"));
                };
                if args.pos.len() > 1 {
                    return Err(Exc::type_error(format!(
                        "dict expected at most 1 argument, got {}",
                        args.pos.len()
                    )));
                }
                // The dictionary that the object is already takes them in: a
                // second call adds to what the first left.
                let items = i
                    .attrs
                    .borrow_mut()
                    .entry(Rc::from(ITEMS))
                    .or_insert_with(|| Value::dict(crate::Dict::default()))
                    .clone();
                crate::methods::call(ctx, &items, "update", args)?;
                Ok(Value::None)
            },
        },
        special!("__getitem__", 1, |ctx, object, items, others| {
            let key = &others[0];
            // It is looked up once. What is not there is asked of the class,
            // when it says so.
            let found = crate::methods::call(
                ctx,
                items,
                "get",
                Args::new().pos(key.clone()).pos(Value::Unbound),
            )?;
            if !matches!(found, Value::Unbound) {
                return Ok(found);
            }
            match special(object, "__missing__", &[key])? {
                Some(given) => Ok(given),
                None => crate::ops::getitem(ctx, items, key),
            }
        }),
        special!("__setitem__", 2, |ctx, _, items, others| {
            crate::ops::setitem(ctx, items, others[0].clone(), others[1].clone())
                .map(|()| Value::None)
        }),
        special!("__delitem__", 1, |_, _, items, others| {
            crate::ops::delitem(items, &others[0]).map(|()| Value::None)
        }),
        special!("__contains__", 1, |ctx, _, items, others| {
            crate::ops::contains(ctx, items, &others[0]).map(Value::Bool)
        }),
        special!("__len__", 0, |ctx, _, items, _| {
            crate::builtins::call(ctx, "len", Args::new().pos(items.clone()))
        }),
        special!("__iter__", 0, |_, _, items, _| {
            crate::iter(items).map(crate::Iter::into_value)
        }),
        special!("__repr__", 0, |_, _, items, _| {
            Ok(Value::str(crate::format::repr(items)))
        }),
        // Equal to whatever dictionary holds the same.
        special!("__eq__", 1, |_, _, items, others| {
            let other = match &others[0] {
                other @ (Value::Dict(_) | Value::FrozenDict(_)) => other.clone(),
                other => match items_of(other) {
                    Ok(other) => other,
                    Err(_) => return Ok(Value::Builtin("NotImplemented")),
                },
            };
            // One that holds itself is equal to itself.
            Ok(Value::Bool(
                crate::ops::is(items, &other) || crate::ops::eq(items, &other)?,
            ))
        }),
        method!("get"),
        method!("items"),
        method!("keys"),
        method!("values"),
        method!("pop"),
        method!("setdefault"),
        method!("update"),
        method!("clear"),
    ];
    MEMBERS.iter().find(|m| m.name == name)
}

/// A class of the program.
pub struct Class {
    /// Its qualified name.
    pub name: &'static str,
    /// The qualified names of the class and of those it derives from, in the
    /// order in which a member is looked up.
    pub mro: &'static [&'static str],
    pub root: Root,
    /// Its own members.
    pub members: &'static [Member],
    /// What its source defines besides them, which is not compiled.
    pub missing: &'static [&'static str],
    /// The members of an enumeration, in the order of the source.
    pub items: &'static [&'static str],
}

impl Class {
    pub fn short(&self) -> &'static str {
        self.name.rsplit('.').next().unwrap_or(self.name)
    }

    pub fn derives_from(&self, other: &str) -> bool {
        self.mro.contains(&other)
    }

    fn is_enum(&self) -> bool {
        matches!(self.root, Root::Enum | Root::IntEnum)
    }
}

/// The context that an object was made in, which does not keep it alive: a
/// module-level value may be such an object.
struct Within {
    host: Weak<dyn Host>,
    globals: Weak<RefCell<BTreeMap<&'static str, Value>>>,
    results: Weak<Results>,
    methods: &'static [crate::Method],
    classes: &'static [Class],
    places: &'static Places,
    codebook: &'static Codebook,
    python_minor: u8,
}

/// An object of a class of the program.
pub struct Instance {
    pub class: &'static Class,
    pub attrs: RefCell<IndexMap<Rc<str>, Value>>,
    /// The number that a member of an `IntEnum` is.
    pub number: Option<i64>,
    /// The number that an object is whose class derives from `float`.
    pub real: Option<f64>,
    within: Within,
}

impl Instance {
    fn new(ctx: &Ctx, class: &'static Class, number: Option<i64>) -> Rc<Self> {
        Rc::new(Self::plain(ctx, class, number))
    }

    fn plain(ctx: &Ctx, class: &'static Class, number: Option<i64>) -> Self {
        Self {
            class,
            attrs: RefCell::default(),
            number,
            real: None,
            within: Within {
                host: Rc::downgrade(&ctx.host),
                globals: Rc::downgrade(&ctx.globals),
                results: Rc::downgrade(&ctx.results),
                methods: ctx.methods,
                classes: ctx.classes,
                places: ctx.places,
                codebook: ctx.codebook,
                python_minor: ctx.python_minor,
            },
        }
    }

    pub(crate) fn ctx(&self) -> R<Ctx> {
        let of = &self.within;
        let results = of.results.upgrade();
        match (of.host.upgrade(), of.globals.upgrade(), results) {
            (Some(host), Some(globals), Some(results)) => Ok(Ctx {
                host,
                globals,
                results,
                methods: of.methods,
                classes: of.classes,
                places: of.places,
                codebook: of.codebook,
                python_minor: of.python_minor,
            }),
            _ => Err(Exc::not_lowered("an object that outlives its program")),
        }
    }
}

thread_local! {
    /// What a special method raised where the runtime has no way to say so: in
    /// a comparison within a container, say. The function that this happened in
    /// ends with it.
    static RAISED: RefCell<Option<Exc>> = const { RefCell::new(None) };
}

/// Take what a special method raised.
pub(crate) fn raised() -> Option<Exc> {
    RAISED.with(|raised| raised.borrow_mut().take())
}

/// The value, or `other` and what was raised for later.
fn kept<T>(result: R<T>, other: T) -> T {
    result.unwrap_or_else(|e| {
        RAISED.with(|raised| {
            raised.borrow_mut().get_or_insert(e);
        });
        other
    })
}

/// Where the classes of a table are, for all who look members up in it: worked
/// out once for each table and kept for as long as the process runs.
pub(crate) struct Places {
    /// For each class the places of those in its `mro`, none for one that the
    /// table does not have.
    mro: Vec<Vec<Option<usize>>>,
    /// For each class a bit for each name that it may say something of. One whose
    /// bit is not there it has not; the bit of another name may be the same.
    names: Vec<u64>,
}

impl Places {
    pub(crate) fn of(classes: &'static [Class]) -> &'static Self {
        static KNOWN: Mutex<BTreeMap<(usize, usize), &'static Places>> =
            Mutex::new(BTreeMap::new());
        let table = (classes.as_ptr().addr(), classes.len());
        let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        known
            .entry(table)
            .or_insert_with(|| Box::leak(Box::new(Self::new(classes))))
    }

    fn new(classes: &[Class]) -> Self {
        let at = |name: &&str| classes.binary_search_by(|c| c.name.cmp(name)).ok();
        let mro = classes.iter().map(|c| c.mro.iter().map(at).collect());
        let names = classes.iter().map(|class| match class.root {
            Root::Unknown => u64::MAX,
            _ => {
                let own = class.members.iter().map(|m| m.name);
                let all = own.chain(class.missing.iter().copied());
                all.fold(0, |bits, name| bits | Self::bit(name))
            }
        });
        Self {
            mro: mro.collect(),
            names: names.collect(),
        }
    }

    /// The bit of a name, one of 64.
    fn bit(name: &str) -> u64 {
        let mix = |sum: u64, byte: u8| (sum ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        1 << (name.bytes().fold(0xcbf2_9ce4_8422_2325, mix) >> 58)
    }

    /// The places of the classes in the `mro` of `class`, if it is one of the table.
    fn ancestors(
        &self,
        classes: &'static [Class],
        class: &'static Class,
    ) -> Option<&[Option<usize>]> {
        let from = std::ptr::from_ref(class)
            .addr()
            .checked_sub(classes.as_ptr().addr())?;
        let at = from / size_of::<Class>();
        self.mro.get(at).map(Vec::as_slice)
    }
}

/// Look a member up, after the class `after` if one is given. What the source
/// has but nobody compiled is an error and not absent.
fn find(
    ctx: &Ctx,
    class: &'static Class,
    name: &str,
    after: Option<&str>,
    setter: bool,
) -> R<Option<&'static Member>> {
    let start = after.map_or(0, |after| {
        let at = class.mro.iter().position(|c| *c == after);
        at.map_or(class.mro.len(), |at| at + 1)
    });
    let bit = Places::bit(name);
    let ancestors = ctx.places.ancestors(ctx.classes, class);
    for (n, of) in class.mro.iter().enumerate().skip(start) {
        let of = match ancestors.map(|all| all[n]) {
            // Neither the class nor what is known to be missing has the name.
            Some(Some(at)) if ctx.places.names[at] & bit == 0 => continue,
            Some(Some(at)) => &ctx.classes[at],
            _ => named_class(ctx, of)?,
        };
        let own = |m: &&Member| m.name == name && (m.bind == Bind::Setter) == setter;
        if let Some(member) = of.members.iter().find(own) {
            return Ok(Some(member));
        }
        if of.missing.contains(&name) {
            return Err(Exc::not_lowered(format!("{}.{name}", of.name)));
        }
        if of.root == Root::Unknown {
            return Err(Exc::not_lowered(format!("{}.{name}, if any", of.name)));
        }
    }
    if class.root == Root::Dict && !setter {
        return Ok(of_dict(name));
    }
    if class.root == Root::NamedTuple && !setter {
        return Ok(of_named_tuple(name));
    }
    Ok(None)
}

fn named_class(ctx: &Ctx, name: &str) -> R<&'static Class> {
    let at = ctx.classes.binary_search_by(|c| c.name.cmp(name));
    at.map(|at| &ctx.classes[at])
        .map_err(|_| Exc::not_lowered(format!("the class {name}")))
}

/// A class of the program by its qualified name.
pub fn named(ctx: &Ctx, name: &str) -> R {
    named_class(ctx, name).map(Value::Class)
}

/// `f` with `this` before its arguments.
fn with(f: fn(&Ctx, Args) -> R, name: &str, this: Value) -> Value {
    bound(name, move |ctx, mut args: Args| {
        args.pos.insert(0, this.clone());
        f(ctx, args)
    })
}

/// A member as it is read from an object, or from its class for `None`.
fn read(ctx: &Ctx, member: &'static Member, this: Option<&Value>, class: &Value) -> R {
    let given = |value: &Value| (member.f)(ctx, Args::new().pos(value.clone()));
    Ok(match (member.bind, this) {
        (Bind::Method, Some(this)) => with(member.f, member.name, this.clone()),
        (Bind::Method | Bind::Static, _) => func(member.name, member.f),
        (Bind::Class, _) => with(member.f, member.name, class.clone()),
        (Bind::Property, Some(this)) => given(this)?,
        (Bind::Cached, Some(this)) => {
            let value = given(this)?;
            if let Value::Instance(i) = this {
                let mut attrs = i.attrs.borrow_mut();
                attrs.insert(member.name.into(), value.clone());
            }
            value
        }
        (Bind::ClassProperty, _) => given(class)?,
        (Bind::Value, this) => match ((member.f)(ctx, Args::new())?, this) {
            // Read from an object, a function is bound to it.
            (Value::Func(f), Some(this)) if f.is_bound() => {
                let (this, name) = (this.clone(), Rc::clone(&f.name));
                bound(&name, move |ctx, mut args: Args| {
                    args.pos.insert(0, this.clone());
                    (f.f)(ctx, args)
                })
            }
            (value, _) => value,
        },
        (Bind::Property | Bind::Cached | Bind::Setter, _) => {
            return Err(Exc::not_lowered(format!("the property {}", member.name)));
        }
    })
}

/// The class of a field, when it is one of the program.
pub(crate) fn of_field(ctx: &Ctx, field: &(Rc<str>, Rc<str>)) -> R<Option<&'static Class>> {
    let class = ctx.host.field_class(&field.0, &field.1);
    class.map(|name| named_class(ctx, name)).transpose()
}

/// The class and the object that a member is looked up for.
fn parts<'a>(ctx: &Ctx, value: &'a Value) -> R<Option<(&'static Class, Option<&'a Value>)>> {
    Ok(match value {
        Value::Instance(i) => Some((i.class, Some(value))),
        Value::Class(class) => Some((class, None)),
        Value::Field(field) => of_field(ctx, field)?.map(|class| (class, Some(value))),
        _ => None,
    })
}

/// `value.name` of an object or a class; `None` when there is no such thing.
pub(crate) fn attr(ctx: &Ctx, value: &Value, name: &str) -> R<Option<Value>> {
    let Some((class, this)) = parts(ctx, value)? else {
        return Ok(None);
    };
    let own = Value::Class(class);
    let member = find(ctx, class, name, None, false);
    let of_object = || match value {
        Value::Instance(i) => i.attrs.borrow().get(name).cloned(),
        _ => None,
    };
    if this.is_some() {
        // A property comes before what the object has, anything else after it.
        let property = matches!(&member, Ok(Some(m)) if m.bind == Bind::Property);
        if !property && let Some(value) = of_object() {
            return Ok(Some(value));
        }
    } else if class.is_enum() && class.items.contains(&name) {
        return item(ctx, class, name).map(Some);
    } else if name == "__name__" {
        return Ok(Some(Value::str(class.short())));
    }
    if let Some(member) = member? {
        return read(ctx, member, this, &own).map(Some);
    }
    if class.root == Root::NamedTuple && REFUSED.contains(&name) {
        return Err(Exc::not_lowered(format!("{name} of a NamedTuple")));
    }
    if this.is_some()
        && let Some(fallback) = find(ctx, class, "__getattr__", None, false)?
    {
        let args = Args::new().pos(value.clone()).pos(Value::str(name));
        return (fallback.f)(ctx, args).map(Some);
    }
    Ok(None)
}

/// `field.name`, as its class and what it has of its own say. `None` is for the
/// host to answer: the member is left out of the class, or there is none.
pub(crate) fn field_member(
    ctx: &Ctx,
    value: &Value,
    field: &(Rc<str>, Rc<str>),
    name: &str,
) -> R<Option<Value>> {
    let Some(class) = of_field(ctx, field)? else {
        return Ok(None);
    };
    let whole = Value::Class(class);
    // What was left out fails to be found, which is no failure of a member.
    let member = find(ctx, class, name, None, false);
    if let Ok(Some(member)) = &member
        && member.bind == Bind::Property
    {
        return read(ctx, member, Some(value), &whole).map(Some);
    }
    if let Some(own) = ctx.host.field_own(ctx, &field.0, &field.1, name)? {
        return Ok(Some(own));
    }
    match member {
        Ok(Some(member)) => read(ctx, member, Some(value), &whole).map(Some),
        Ok(None) => match find(ctx, class, "__getattr__", None, false)? {
            Some(fallback) => {
                let args = Args::new().pos(value.clone()).pos(Value::str(name));
                (fallback.f)(ctx, args).map(Some)
            }
            None => Ok(None),
        },
        Err(_) => Ok(None),
    }
}

/// `getattr(field, name)` for a name that only the run knows: `None` when
/// neither the field nor its class has it. What the class has in its source
/// and nobody compiled is the host's, as is all of a field without a class.
pub(crate) fn field_named(
    ctx: &Ctx,
    value: &Value,
    field: &(Rc<str>, Rc<str>),
    name: &str,
) -> R<Option<Value>> {
    let host = || ctx.host.field_attr(&field.0, &field.1, name).map(Some);
    let Some(class) = of_field(ctx, field)? else {
        return host();
    };
    match field_member(ctx, value, field, name)? {
        Some(found) => Ok(Some(found)),
        None if matches!(find(ctx, class, name, None, false), Ok(None)) => Ok(None),
        None => host(),
    }
}

/// `field.name(...)`.
pub(crate) fn call_field(ctx: &Ctx, value: &Value, name: &'static str, args: Args) -> R {
    let Value::Field(field) = value else {
        return Err(crate::ops::no_attribute(value, name));
    };
    match field_member(ctx, value, field, name)? {
        Some(f) => call(ctx, &f, args),
        None => ctx.host.field_call(ctx, &field.0, &field.1, name, args),
    }
}

/// `value.name(...)` of an object or a class.
pub(crate) fn call_method(ctx: &Ctx, value: &Value, name: &'static str, mut args: Args) -> R {
    if let Value::Instance(i) = value
        && !i.attrs.borrow().contains_key(name)
        && let Some(member) = find(ctx, i.class, name, None, false)?
        && member.bind == Bind::Method
    {
        args.pos.insert(0, value.clone());
        return (member.f)(ctx, args);
    }
    let f = attr(ctx, value, name)?.ok_or_else(|| crate::ops::no_attribute(value, name))?;
    call(ctx, &f, args)
}

/// `value.name = new`.
pub(crate) fn setattr(ctx: &Ctx, value: &Value, name: &str, new: Value) -> R<()> {
    let Value::Instance(instance) = value else {
        return Err(Exc::not_lowered(format!("assigning to {name} of a class")));
    };
    if let Some(own) = find(ctx, instance.class, "__setattr__", None, false)? {
        let args = Args::new().pos(value.clone()).pos(Value::str(name));
        return (own.f)(ctx, args.pos(new)).map(|_| ());
    }
    set_plainly(ctx, value, name, new)
}

/// `object.__setattr__(value, name, new)`.
pub(crate) fn set_plainly(ctx: &Ctx, value: &Value, name: &str, new: Value) -> R<()> {
    let Value::Instance(instance) = value else {
        return Err(Exc::not_lowered(format!(
            "object.__setattr__ of a {}",
            value.type_name()
        )));
    };
    if instance.class.root == Root::NamedTuple {
        return Err(Exc::not_lowered("an attribute that a NamedTuple is given"));
    }
    if let Some(setter) = find(ctx, instance.class, name, None, true)? {
        let args = Args::new().pos(value.clone()).pos(new);
        return (setter.f)(ctx, args).map(|_| ());
    }
    if let Some(member) = find(ctx, instance.class, name, None, false)?
        && member.bind == Bind::Property
    {
        return Err(Exc::new(
            "AttributeError",
            format!(
                "property '{name}' of '{}' object has no setter",
                instance.class.short()
            ),
        ));
    }
    instance.attrs.borrow_mut().insert(name.into(), new);
    Ok(())
}

/// `super().name` in a member of the class `of`, on what its first parameter
/// is: an object or a class.
pub fn super_attr(ctx: &Ctx, of: &str, first: &Value, name: &str) -> R {
    let Some((class, this)) = parts(ctx, first)? else {
        return Err(Exc::type_error(
            "super(type, obj): obj must be an instance or subtype of type",
        ));
    };
    if let Some(member) = find(ctx, class, name, Some(of), false)? {
        return read(ctx, member, this, &Value::Class(class));
    }
    // What `object` has.
    let first = first.clone();
    Ok(match name {
        "__new__" if class.root == Root::Float => Value::Builtin("float.__new__"),
        "__new__" => Value::Builtin("object.__new__"),
        "__init__" => func(name, |_, args: Args| {
            if args.pos.is_empty() && args.kw.is_empty() {
                Ok(Value::None)
            } else {
                Err(Exc::type_error(
                    "object.__init__() takes exactly one argument (the instance to initialize)",
                ))
            }
        }),
        "__setattr__" => func(name, move |ctx, mut args: Args| {
            args.pos.insert(0, first.clone());
            crate::builtins::call(ctx, "object.__setattr__", args)
        }),
        _ => {
            return Err(Exc::new(
                "AttributeError",
                format!("'super' object has no attribute '{name}'"),
            ));
        }
    })
}

/// `super().name(...)`.
pub fn super_call(ctx: &Ctx, of: &str, first: &Value, name: &str, args: Args) -> R {
    call(ctx, &super_attr(ctx, of, first, name)?, args)
}

/// `object.__new__(class)`.
pub(crate) fn new(ctx: &Ctx, class: &Value) -> R {
    match class {
        Value::Class(class) if class.root == Root::Object => {
            Ok(Value::Instance(Instance::new(ctx, class, None)))
        }
        // An empty dictionary, also where `__init__` does not come to `dict`'s.
        Value::Class(class) if class.root == Root::Dict => {
            let made = Instance::new(ctx, class, None);
            let empty = Value::dict(crate::Dict::default());
            made.attrs.borrow_mut().insert(Rc::from(ITEMS), empty);
            Ok(Value::Instance(made))
        }
        other => Err(Exc::not_lowered(format!(
            "object.__new__ of {}",
            crate::format::repr(other)
        ))),
    }
}

/// `float.__new__(class, number)`.
pub(crate) fn new_float(ctx: &Ctx, class: &Value, number: f64) -> R {
    match class {
        Value::Class(class) if class.root == Root::Float => {
            let mut made = Instance::plain(ctx, class, None);
            made.real = Some(number);
            Ok(Value::Instance(Rc::new(made)))
        }
        other => Err(Exc::not_lowered(format!(
            "float.__new__ of {}",
            crate::format::repr(other)
        ))),
    }
}

/// `class(...)`.
pub(crate) fn construct(ctx: &Ctx, class: &'static Class, args: Args) -> R {
    let own = Value::Class(class);
    if class.is_enum() {
        let mut p = crate::Params::new(class.short(), args);
        let wanted = p.required("value")?;
        p.finish()?;
        for item in items(ctx, class)? {
            if let Value::Instance(i) = &item
                && let Some(value) = i.attrs.borrow().get("value")
                && (value.py_eq(&wanted) || crate::ops::is(&item, &wanted))
            {
                return Ok(item.clone());
            }
        }
        let shown = crate::format::repr(&wanted);
        let message = format!("{shown} is not a valid {}", class.short());
        return Err(Exc::new("ValueError", message));
    }
    if class.root == Root::NamedTuple {
        return named_tuple(ctx, class, args);
    }
    let init = find(ctx, class, "__init__", None, false)?;
    let made = match find(ctx, class, "__new__", None, false)? {
        Some(make) => {
            let mut args = args.clone();
            args.pos.insert(0, own);
            (make.f)(ctx, args)?
        }
        None if class.root == Root::Float => {
            let mut args = args.clone();
            args.pos.insert(0, own);
            crate::builtins::call(ctx, "float.__new__", args)?
        }
        None if init.is_none() && !(args.pos.is_empty() && args.kw.is_empty()) => {
            let message = format!("{}() takes no arguments", class.short());
            return Err(Exc::type_error(message));
        }
        None => new(ctx, &own)?,
    };
    // Whatever `__new__` gives is initialised when it is one of these.
    if let Value::Instance(i) = &made
        && i.class.derives_from(class.name)
        && let Some(init) = find(ctx, i.class, "__init__", None, false)?
    {
        let mut args = args;
        args.pos.insert(0, made.clone());
        (init.f)(ctx, args)?;
    }
    Ok(made)
}

/// A member of an enumeration. The compiler keeps the one there is.
pub fn enum_item(ctx: &Ctx, class: &str, name: &str, value: Value) -> R {
    let class = named_class(ctx, class)?;
    let number = match (&value, class.root) {
        (Value::Int(n), Root::IntEnum) => Some(*n),
        (_, Root::Enum) => None,
        _ => return Err(Exc::not_lowered(format!("{}.{name}", class.name))),
    };
    let item = Instance::new(ctx, class, number);
    for (attr, value) in [
        ("name", Value::str(name)),
        ("_name_", Value::str(name)),
        ("value", value.clone()),
        ("_value_", value),
    ] {
        item.attrs.borrow_mut().insert(attr.into(), value);
    }
    Ok(Value::Instance(item))
}

fn item(ctx: &Ctx, class: &'static Class, name: &str) -> R {
    match find(ctx, class, name, None, false)? {
        Some(member) => (member.f)(ctx, Args::new()),
        None => Err(Exc::not_lowered(format!("{}.{name}", class.name))),
    }
}

/// The members of an enumeration.
pub(crate) fn items(ctx: &Ctx, class: &'static Class) -> R<Vec<Value>> {
    if !class.is_enum() {
        let message = format!("'type' object '{}' is not iterable", class.short());
        return Err(Exc::type_error(message));
    }
    class
        .items
        .iter()
        .map(|name| item(ctx, class, name))
        .collect()
}

/// What the special method `name` gives, if the class has it.
pub(crate) fn special(value: &Value, name: &str, others: &[&Value]) -> R<Option<Value>> {
    let Value::Instance(instance) = value else {
        return Ok(None);
    };
    let ctx = instance.ctx()?;
    let Some(member) = find(&ctx, instance.class, name, None, false)? else {
        return Ok(None);
    };
    if member.bind != Bind::Method {
        return Err(Exc::not_lowered(format!("{name} that is no method")));
    }
    let args = others
        .iter()
        .fold(Args::new().pos(value.clone()), |args, other| {
            args.pos((*other).clone())
        });
    (member.f)(&ctx, args).map(Some)
}

/// Whether an object has the special method `name`.
pub(crate) fn has(value: &Value, name: &str) -> R<bool> {
    match value {
        Value::Instance(i) => find(&i.ctx()?, i.class, name, None, false).map(|m| m.is_some()),
        _ => Ok(false),
    }
}

/// Whether it does so for an abstract class that asks for it, which `name = None`
/// takes back.
pub(crate) fn offers(value: &Value, name: &str) -> R<bool> {
    let Value::Instance(i) = value else {
        return Ok(false);
    };
    let ctx = i.ctx()?;
    Ok(match find(&ctx, i.class, name, None, false)? {
        Some(m) if m.bind == Bind::Value => !matches!((m.f)(&ctx, Args::new())?, Value::None),
        found => found.is_some(),
    })
}

/// As [`special`], with `NotImplemented` as no answer.
fn answer(value: &Value, name: &str, other: &Value) -> R<Option<Value>> {
    let given = special(value, name, &[other])?;
    Ok(given.filter(|v| !matches!(v, Value::Builtin("NotImplemented"))))
}

/// Whether the class of `b` derives from that of `a` and is another one.
fn is_heir(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Instance(a), Value::Instance(b)) => {
            a.class.name != b.class.name && b.class.derives_from(a.class.name)
        }
        _ => false,
    }
}

/// Whether `b` has another method `name` than `a`.
fn has_its_own(a: &Value, b: &Value, name: &str) -> R<bool> {
    let method = |value: &Value| match value {
        Value::Instance(i) => find(&i.ctx()?, i.class, name, None, false),
        _ => Ok(None),
    };
    Ok(match (method(a)?, method(b)?) {
        (Some(a), Some(b)) => !std::ptr::eq(a, b),
        (_, b) => b.is_some(),
    })
}

/// `a op b` by the special methods of the two, where one is an object of the
/// program. For arithmetic, objects of one class have had their say with the
/// first method, and that of an heir comes first only when it is its own. A
/// comparison knows neither rule.
pub(crate) fn operate(a: &Value, b: &Value, name: &str, reflected: &str) -> R<Option<Value>> {
    if !matches!(a, Value::Instance(_)) && !matches!(b, Value::Instance(_)) {
        return Ok(None);
    }
    let compares = matches!(name, "__lt__" | "__le__" | "__gt__" | "__ge__");
    let same =
        matches!((a, b), (Value::Instance(a), Value::Instance(b)) if a.class.name == b.class.name);
    let first = is_heir(a, b) && (compares || has_its_own(a, b, reflected)?);
    if first && let Some(value) = answer(b, reflected, a)? {
        return Ok(Some(value));
    }
    if let Some(value) = answer(a, name, b)? {
        return Ok(Some(value));
    }
    if first || same && !compares {
        return Ok(None);
    }
    answer(b, reflected, a)
}

/// `a == b`, where one is an object of the program. An `__eq__` may give what
/// is no bool, which `shown` is an expression that would have it as its value.
/// Whoever looks for something asks only whether it is true.
pub(crate) fn equal(a: &Value, b: &Value, shown: bool) -> bool {
    let decide = || -> R<bool> {
        let heir = is_heir(a, b);
        let (first, second) = if heir { (b, a) } else { (a, b) };
        for (this, other) in [(first, second), (second, first)] {
            match answer(this, "__eq__", other)? {
                Some(Value::Bool(equal)) => return Ok(equal),
                Some(_) if shown => {
                    return Err(Exc::not_lowered("an __eq__ that gives no bool"));
                }
                // It may be what is changed right now, which cannot be read.
                Some(Value::List(_) | Value::Set(_) | Value::Dict(_) | Value::View(..)) => {
                    return Err(Exc::not_lowered("an __eq__ that gives a container"));
                }
                Some(other) => return crate::ops::truth(&other),
                None => {}
            }
        }
        // Numbers, or the same object.
        let number = |v: &Value| match v {
            Value::Instance(i) => i.number.map(Value::Int).or(i.real.map(Value::Float)),
            v => Some(v.clone()),
        };
        Ok(crate::ops::is(a, b)
            || matches!((number(a), number(b)), (Some(a), Some(b)) if a.py_eq(&b)))
    };
    kept(decide(), false)
}

/// The hash of an object that says what it is; `None` for one that is hashed by
/// what object it is.
pub(crate) fn hash(value: &Value) -> Option<i64> {
    let given = special(value, "__hash__", &[]).and_then(|given| match given {
        None => Ok(None),
        Some(Value::Int(n)) => Ok(Some(n)),
        Some(Value::Bool(b)) => Ok(Some(b.into())),
        Some(_) => Err(Exc::type_error("__hash__ method should return an integer")),
    });
    kept(given, None)
}

/// Whether an object can be hashed: not when its class says how two are equal
/// and not how one is hashed.
pub(crate) fn check_hashable(value: &Value) -> R<()> {
    let Value::Instance(i) = value else {
        return Ok(());
    };
    if let Some(tuple) = as_tuple(value)? {
        // It has the hash of the tuple, which it is equal to.
        crate::value::Key::new(tuple)?;
        return Err(Exc::not_lowered("the hash of a NamedTuple"));
    }
    if i.real.is_some() {
        return Err(Exc::not_lowered(format!("the hash of a {}", i.class.name)));
    }
    let ctx = i.ctx()?;
    let place = |name| -> R<Option<usize>> {
        for (at, of) in i.class.mro.iter().enumerate() {
            let of = named_class(&ctx, of)?;
            if of.members.iter().any(|m| m.name == name) || of.missing.contains(&name) {
                return Ok(Some(at));
            }
        }
        Ok(None)
    };
    match (place("__hash__")?, place("__eq__")?) {
        (None, Some(_)) => {}
        (Some(hash), Some(eq)) if eq < hash => {}
        (Some(_), _) => return special(value, "__hash__", &[]).map(|_| ()),
        (None, None) => return Ok(()),
    }
    let message = format!("unhashable type: '{}'", i.class.short());
    Err(Exc::type_error(message))
}

/// `len(value)`; `None` for an object without one.
pub(crate) fn len(value: &Value) -> R<Option<i64>> {
    let length = match special(value, "__len__", &[])? {
        None => return Ok(None),
        Some(Value::Int(n)) => n,
        Some(Value::Bool(b)) => b.into(),
        Some(other) => {
            return Err(Exc::type_error(format!(
                "'{}' object cannot be interpreted as an integer",
                other.type_name()
            )));
        }
    };
    if length < 0 {
        return Err(Exc::new("ValueError", "__len__() should return >= 0"));
    }
    Ok(Some(length))
}

pub(crate) fn truthy(value: &Value) -> bool {
    let decide = || -> R<bool> {
        match special(value, "__bool__", &[])? {
            None => {}
            Some(Value::Bool(answer)) => return Ok(answer),
            Some(other) => {
                return Err(Exc::type_error(format!(
                    "__bool__ should return bool, returned {}",
                    other.type_name()
                )));
            }
        }
        if let Some(length) = len(value)? {
            return Ok(length != 0);
        }
        Ok(!matches!(value, Value::Instance(i) if i.number == Some(0) || i.real == Some(0.0)))
    };
    kept(decide(), true)
}

/// `str(value)` with `name` as `__str__`, or `repr(value)`.
pub(crate) fn text(value: &Value, name: &str) -> String {
    let decide = || -> R<String> {
        for name in [name, "__repr__"] {
            if let Some(Value::Str(text)) = special(value, name, &[])? {
                return Ok(text.to_string());
            }
        }
        let Value::Instance(i) = value else {
            return Ok(String::new());
        };
        if let Some(real) = i.real {
            return Ok(crate::format::repr(&Value::Float(real)));
        }
        let attrs = i.attrs.borrow();
        let shown = |attr| attrs.get(attr).map(crate::format::repr).unwrap_or_default();
        let item = attrs.get("name").map(crate::format::str);
        match (i.class.root, item) {
            (Root::IntEnum, Some(_)) if name == "__str__" => Ok(shown("value")),
            (Root::Enum, Some(item)) if name == "__str__" => {
                Ok(format!("{}.{item}", i.class.short()))
            }
            (Root::Enum | Root::IntEnum, Some(item)) => {
                Ok(format!("<{}.{item}: {}>", i.class.short(), shown("value")))
            }
            // It would say where in memory the object is.
            _ => Err(Exc::not_lowered(format!("the text of a {}", i.class.name))),
        }
    };
    kept(decide(), String::new())
}

pub(crate) fn iter(value: &Value) -> R<Option<crate::Iter>> {
    match value {
        Value::Instance(_) => match special(value, "__iter__", &[])? {
            // One that advances itself, or any other iterator.
            Some(items @ Value::Instance(_)) => {
                if !has(&items, "__next__")? {
                    return Err(Exc::type_error(format!(
                        "iter() returned non-iterator of type '{}'",
                        items.type_name()
                    )));
                }
                Ok(Some(crate::Iter::Object(items)))
            }
            Some(items) => crate::iter(&items).map(Some),
            None => Ok(None),
        },
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops;
    use crate::value::Records;

    fn own(name: &'static str, bind: Bind, f: fn(&Ctx, Args) -> R) -> Member {
        Member { name, bind, f }
    }

    fn classes() -> &'static [Class] {
        let class = |name, mro, members: Vec<Member>, missing| Class {
            name,
            mro,
            root: Root::Object,
            members: members.leak(),
            missing,
            items: &[],
        };
        let shown = |ctx: &Ctx, args: Args| {
            let name = ops::attr(ctx, &args.pos[0], "name")?;
            Ok(Value::str(format!("<{}>", crate::format::str(&name))))
        };
        vec![
            class(
                "f.Base",
                &["f.Base"],
                vec![
                    own("index", Bind::Value, |_, _| Ok(Value::str("none"))),
                    own("is_text", Bind::Value, |_, _| Ok(Value::Bool(false))),
                    own("shown", Bind::Method, shown),
                    own("title", Bind::Property, |_, _| Ok(Value::str("title"))),
                    own("broken", Bind::Property, |_, _| {
                        Err(Exc::not_lowered("of a property"))
                    }),
                ],
                &["left_out"],
            ),
            class(
                "f.Char",
                &["f.Char", "f.Base"],
                vec![
                    own("is_text", Bind::Value, |_, _| Ok(Value::Bool(true))),
                    own("shown", Bind::Method, |ctx, args| {
                        let base = super_call(ctx, "f.Char", &args.pos[0], "shown", Args::new())?;
                        Ok(Value::str(format!("{}!", crate::format::str(&base))))
                    }),
                ],
                &[],
            ),
        ]
        .leak()
    }

    struct Fields;

    impl Host for Fields {
        fn field_type(&self, _: &str, _: &str) -> Option<crate::FieldType> {
            None
        }
        fn field(&self, _: &Ctx, _: &Records, name: &str) -> R {
            Err(Exc::not_lowered(name))
        }
        fn field_class(&self, _: &str, name: &str) -> Option<&str> {
            (name != "plain").then_some("f.Char")
        }
        fn field_own(&self, _: &Ctx, _: &str, name: &str, attr: &str) -> R<Option<Value>> {
            Ok(match attr {
                "name" | "title" => Some(Value::str(name)),
                "index" if name == "sorted" => Some(Value::str("btree")),
                "shown" if name == "sorted" => Some(func("shown", |_, _| Ok(Value::str("own")))),
                _ => None,
            })
        }
        fn field_attr(&self, _: &str, _: &str, attr: &str) -> R {
            Ok(Value::str(format!("host.{attr}")))
        }
        fn field_call(&self, _: &Ctx, _: &str, _: &str, method: &str, _: Args) -> R {
            Ok(Value::str(format!("host.{method}()")))
        }
    }

    #[test]
    fn a_field_has_what_its_class_has() {
        let ctx = Ctx::new(Rc::new(Fields), &[], 12).with_classes(classes());
        let field = |name: &str| Value::Field(Rc::new(("m".into(), name.into())));
        let attr = |of: &str, name| crate::format::str(&ops::attr(&ctx, &field(of), name).unwrap());
        // Its own, then the class, of which a property comes first.
        assert_eq!(attr("sorted", "index"), "btree");
        assert_eq!(attr("code", "index"), "none");
        assert_eq!(attr("code", "is_text"), "True");
        assert_eq!(attr("code", "title"), "title");
        // What is not compiled, or of no class, is the host's.
        assert_eq!(attr("code", "left_out"), "host.left_out");
        assert_eq!(attr("plain", "is_text"), "host.is_text");
        let call = |of: &str, name| {
            let given = ops::call_method(&ctx, &field(of), name, Args::new());
            crate::format::str(&given.unwrap())
        };
        assert_eq!(call("code", "shown"), "<code>!");
        assert_eq!(call("sorted", "shown"), "own");
        // What fails in a member is no reason to ask the host.
        let broken = ops::attr(&ctx, &field("code"), "broken").unwrap_err();
        assert!(broken.to_string().contains("of a property"), "{broken}");
        assert_eq!(call("code", "left_out"), "host.left_out()");
        assert_eq!(call("plain", "shown"), "host.shown()");
        let is_base = |of: &str| {
            let args = Args::new()
                .pos(field(of))
                .pos(named(&ctx, "f.Base").unwrap());
            crate::builtins::call(&ctx, "isinstance", args)
                .unwrap()
                .truthy()
        };
        assert!(is_base("code") && !is_base("plain"));
        // By a name that only the run knows: what no class has is missing,
        // and what was left out is still the host's.
        let named = |of: &str, name: &str| {
            let args = Args::new().pos(field(of)).pos(Value::str(name));
            let found = crate::builtins::call(&ctx, "getattr", args.pos(Value::Int(0)));
            crate::format::str(&found.unwrap())
        };
        assert_eq!(named("sorted", "index"), "btree");
        assert_eq!(named("code", "is_text"), "True");
        assert_eq!(named("code", "tracking"), "0");
        assert_eq!(named("code", "left_out"), "host.left_out");
        assert_eq!(named("plain", "tracking"), "host.tracking");
    }

    /// With more names than there are bits some share one, and each is still found
    /// where it is, passed over where it is not, and an error where nobody knows.
    #[test]
    fn a_member_is_found_by_its_place() {
        fn class(
            name: &'static str,
            mro: &'static [&'static str],
            members: Vec<&'static str>,
            missing: &'static [&'static str],
            root: Root,
        ) -> Class {
            let member = |name| Member {
                name,
                bind: Bind::Static,
                f: |_, _| Ok(Value::None),
            };
            let members: Vec<_> = members.into_iter().map(member).collect();
            Class {
                name,
                mro,
                root,
                members: members.leak(),
                missing,
                items: &[],
            }
        }
        let names: Vec<&'static str> = (0..200).map(|n| &*format!("m{n}").leak()).collect();
        let half = |odd| names.iter().copied().skip(odd).step_by(2).collect();
        let table: &'static [Class] = vec![
            class("a", &["a"], half(0), &["gone"], Root::Object),
            class("b", &["b", "a"], half(1), &[], Root::Object),
            class("c", &["c", "other"], vec!["own"], &[], Root::Object),
            class("d", &["d"], Vec::new(), &[], Root::Unknown),
        ]
        .leak();
        let ctx = Ctx::new(Rc::new(Fields), &[], 12).with_classes(table);
        let look = |at: usize, name: &str, after| {
            let found = find(&ctx, &table[at], name, after, false);
            found.map(|member| member.map(|member| member.name))
        };
        for (n, name) in names.iter().enumerate() {
            assert_eq!(look(1, name, None).unwrap(), Some(*name));
            assert_eq!(look(0, name, None).unwrap().is_some(), n % 2 == 0);
            assert_eq!(look(1, name, Some("b")).unwrap().is_some(), n % 2 == 0);
        }
        assert_eq!(look(1, "nothing", None).unwrap(), None);
        assert!(look(1, "gone", None).is_err());
        assert_eq!(look(2, "own", None).unwrap(), Some("own"));
        // Its ancestor is not in the table, and nobody knows what `d` is made of.
        assert!(look(2, "m0", None).is_err() && look(3, "m0", None).is_err());
        // One that is not in the table at all is looked up as before.
        let apart: &'static [Class] =
            vec![class("e", &["a"], Vec::new(), &[], Root::Object)].leak();
        assert!(find(&ctx, &apart[0], "m0", None, false).unwrap().is_some());
    }
}
