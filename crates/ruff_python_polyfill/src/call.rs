//! Calls: arguments, parameter binding, closures and the method table.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use crate::class::{self, Class};
use crate::host::Host;
use crate::value::{Dict, Exc, Key, R, Value};

/// A method the compiler lowered, or the stub of one it could not.
pub struct Method {
    pub model: &'static str,
    pub name: &'static str,
    pub f: fn(&Ctx, Args) -> R,
}

/// Ends the name of a [`Method`] that reads an attribute.
pub const GETTER: &str = "@get";

/// In the table of methods, what a model that is not in it has.
pub const ANY_MODEL: &str = "";

/// Stands in the table under no name, for a model that has nothing else there
/// and is known all the same.
pub fn nothing(_: &Ctx, _: Args) -> R {
    Err(Exc::not_lowered("a method without a name"))
}

/// The object of `super(Class, object)`, which must be a record of a model that
/// inherits from the class.
pub fn of_model(object: Value, models: &[&str]) -> R {
    match &object {
        Value::Records(r) if models.contains(&&*r.model) => Ok(object),
        _ => Err(Exc::type_error(
            "super(type, obj): obj must be an instance or subtype of type",
        )),
    }
}

/// A module function the compiler lowered, by qualified name.
pub type Function = (&'static str, fn(&Ctx, Args) -> R);

/// What every generated function runs in.
#[derive(Clone)]
pub struct Ctx {
    pub host: Rc<dyn Host>,
    /// Sorted by `(model, name)`.
    pub methods: &'static [Method],
    /// The minor version of the Python 3 whose results are wanted. `sum` over
    /// floats is compensated from 3.12 on.
    pub python_minor: u8,
    /// The classes of the program that are no models, sorted by name.
    pub classes: &'static [Class],
    pub(crate) places: &'static class::Places,
    /// Module-level values, made once and then shared, as a module's are.
    pub(crate) globals: Rc<RefCell<BTreeMap<&'static str, Value>>>,
    /// What methods gave that keep it, by the function and its key.
    pub(crate) results: Rc<Results>,
}

/// Results by the function that gave them and the hash of the key they are kept
/// by, with the key itself.
pub(crate) type Results = RefCell<HashMap<(&'static str, u64), Vec<(Key, Value)>>>;

impl Ctx {
    pub fn new(host: Rc<dyn Host>, methods: &'static [Method], python_minor: u8) -> Self {
        Self {
            host,
            methods,
            python_minor,
            classes: &[],
            places: class::Places::of(&[]),
            globals: Rc::default(),
            results: Rc::default(),
        }
    }

    #[must_use]
    pub fn with_classes(mut self, classes: &'static [Class]) -> Self {
        self.classes = classes;
        self.places = class::Places::of(classes);
        self
    }

    /// The module-level value `name`: `make` runs the first time it is read.
    pub fn global(&self, name: &'static str, make: impl FnOnce(&Self) -> R) -> R {
        let known = self.globals.borrow().get(name).cloned();
        if let Some(value) = known {
            return Ok(value);
        }
        let value = make(self)?;
        stays(&value)?;
        self.globals.borrow_mut().insert(name, value.clone());
        Ok(value)
    }

    /// What a function gave for this key before, or else what `make` gives now.
    pub fn remember(&self, (function, key): (&'static str, Value), make: impl FnOnce() -> R) -> R {
        let key = match Key::new(key) {
            Ok(key) => key,
            // One that cannot be a key is no reason not to call the function.
            Err(e) if &*e.kind == "TypeError" => return make(),
            Err(e) => return Err(e),
        };
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        pending()?;
        let place = (function, hasher.finish());
        // Comparing may run a method of the key, which may come here too.
        let known = self.results.borrow().get(&place).cloned();
        // The last first: `make` may have kept another result for the same key.
        for (other, value) in known.into_iter().flatten().rev() {
            match settled(Ok(other == key)) {
                Ok(true) => return Ok(value),
                Ok(false) => {}
                Err(e) if &*e.kind == "TypeError" => return make(),
                Err(e) => return Err(e),
            }
        }
        let made = if let Some(value) = self.host.remembered(function, &key.0)? {
            value
        } else {
            let made = make()?;
            stays(&made)?;
            self.host.remembers(function, &key.0, &made)?;
            made
        };
        let mut results = self.results.borrow_mut();
        let alike = results.entry(place).or_default();
        alike.push((key, made.clone()));
        Ok(made)
    }

    /// For code compiled before there was [`Ctx::remember`].
    pub fn kept(&self, _: &(&'static str, Value)) -> Option<Value> {
        None
    }

    /// For code compiled before there was [`Ctx::remember`].
    pub fn keep(&self, _: (&'static str, Value), _: &Value) {}

    /// Forget all of it, as a host does when what it was made from changes.
    pub fn forget(&self) {
        self.results.borrow_mut().clear();
    }

    /// Run what the module `name` does when it is imported, the first time. What
    /// asks again meanwhile sees it as it is then.
    pub fn import(&self, name: &'static str, run: impl FnOnce(&Self) -> R<()>) -> R<()> {
        let known = self.globals.borrow().contains_key(name);
        if known {
            return Ok(());
        }
        self.bind(name, Value::None);
        let done = run(self);
        if done.is_err() {
            // As Python forgets a module whose import failed.
            self.globals.borrow_mut().remove(name);
        }
        done
    }

    /// Bind a module-level name.
    pub fn bind(&self, name: &'static str, value: Value) {
        self.globals.borrow_mut().insert(name, value);
    }

    /// What a property or a class attribute of a model is compiled to.
    pub fn getter(&self, model: &str, name: &str) -> Option<&'static Method> {
        let model = self.known(model);
        let wanted = || name.bytes().chain(GETTER.bytes());
        self.methods
            .binary_search_by(|m| {
                let model = m.model.cmp(model);
                model.then_with(|| m.name.bytes().cmp(wanted()))
            })
            .ok()
            .map(|i| &self.methods[i])
    }

    /// A model that the program has methods of, or else the one that stands for
    /// all others.
    fn known<'a>(&self, model: &'a str) -> &'a str {
        let at = self.methods.partition_point(|m| m.model < model);
        let own = self.methods.get(at).is_some_and(|m| m.model == model);
        if own { model } else { ANY_MODEL }
    }

    pub fn method(&self, model: &str, name: &str) -> Option<&'static Method> {
        let model = self.known(model);
        self.methods
            .binary_search_by(|m| (m.model, m.name).cmp(&(model, name)))
            .ok()
            .map(|i| &self.methods[i])
    }
}

/// The arguments of one call.
#[derive(Debug, Clone, Default)]
pub struct Args {
    pub pos: Vec<Value>,
    pub kw: Vec<(Rc<str>, Value)>,
}

/// The arguments of a method with `api.model_create_multi`: a list of values,
/// also where the caller has those of one record.
#[must_use]
pub fn create_multi(mut args: Args) -> Args {
    let mut named = args
        .kw
        .iter_mut()
        .filter(|(name, _)| &**name == "vals_list");
    let given = args.pos.get_mut(1).or(named.next().map(|(_, v)| v));
    if let Some(values) = given
        && matches!(values, Value::Dict(_) | Value::FrozenDict(_))
    {
        *values = Value::list(vec![values.clone()]);
    }
    args
}

/// The arguments of a static method of a model, without the records that it was
/// called on.
#[must_use]
pub fn of_static(mut args: Args) -> Args {
    if !args.pos.is_empty() {
        args.pos.remove(0);
    }
    args
}

/// The arguments of a static method that is called on its class: of no records.
#[must_use]
pub fn on_class(mut args: Args) -> Args {
    args.pos.insert(0, Value::None);
    args
}

impl Args {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn pos(mut self, value: Value) -> Self {
        self.pos.push(value);
        self
    }

    #[must_use]
    pub fn kw(mut self, name: &str, value: Value) -> Self {
        self.kw.push((name.into(), value));
        self
    }

    /// `*value`.
    pub fn star(mut self, value: &Value) -> R<Self> {
        self.pos.extend(crate::iter(value)?.collect()?);
        Ok(self)
    }

    /// `**value`.
    pub fn star_kw(mut self, value: &Value) -> R<Self> {
        if !matches!(value, Value::Dict(_) | Value::FrozenDict(_)) {
            return Err(Exc::type_error("argument after ** must be a mapping"));
        }
        value.with_dict(|d| {
            for (key, value) in &d.map {
                let Value::Str(name) = &key.0 else {
                    return Err(Exc::type_error("keywords must be strings"));
                };
                if self.kw.iter().any(|(k, _)| k == name) {
                    return Err(Exc::type_error(format!(
                        "got multiple values for keyword argument '{name}'"
                    )));
                }
                self.kw.push((Rc::clone(name), value.clone()));
            }
            Ok(())
        })?;
        Ok(self)
    }
}

/// Binds the arguments of a call to parameters, in declaration order.
pub struct Params {
    name: &'static str,
    pos: std::vec::IntoIter<Value>,
    kw: Vec<(Rc<str>, Value)>,
    /// A keyword the call gives twice.
    twice: Option<Rc<str>>,
}

impl Params {
    pub fn new(name: &'static str, args: Args) -> Self {
        let twice = args.kw.iter().enumerate().find_map(|(i, (k, _))| {
            let again = args.kw[..i].iter().any(|(other, _)| other == k);
            again.then(|| Rc::clone(k))
        });
        Self {
            name,
            twice,
            pos: args.pos.into_iter(),
            kw: args.kw,
        }
    }

    fn keyword(&mut self, name: &str) -> Option<Value> {
        let at = self.kw.iter().position(|(k, _)| &**k == name)?;
        Some(self.kw.remove(at).1)
    }

    fn given_once(&self) -> R<()> {
        match &self.twice {
            Some(name) => Err(Exc::type_error(format!(
                "{}() got multiple values for keyword argument '{name}'",
                self.name
            ))),
            None => Ok(()),
        }
    }

    /// The next positional argument, for a parameter that has no keyword.
    pub fn positional_only(&mut self) -> Option<Value> {
        self.pos.next()
    }

    /// The next positional or keyword parameter, when the call gives it.
    pub fn optional(&mut self, name: &str) -> R<Option<Value>> {
        self.given_once()?;
        match (self.pos.next(), self.keyword(name)) {
            (Some(_), Some(_)) => Err(Exc::type_error(format!(
                "{}() got multiple values for argument '{name}'",
                self.name
            ))),
            (value, keyword) => Ok(value.or(keyword)),
        }
    }

    pub fn required(&mut self, name: &str) -> R {
        self.optional(name)?
            .ok_or_else(|| Exc::type_error(format!("{}() missing argument: '{name}'", self.name)))
    }

    /// A keyword-only parameter, when the call gives it.
    pub fn keyword_only(&mut self, name: &str) -> Option<Value> {
        self.keyword(name)
    }

    /// `*args`: the positional arguments left.
    pub fn varargs(&mut self) -> Value {
        Value::tuple(self.pos.by_ref().collect())
    }

    /// `**kwargs`: the keyword arguments left.
    pub fn kwargs(&mut self) -> R {
        self.given_once()?;
        let mut dict = Dict::default();
        for (name, value) in self.kw.drain(..) {
            dict.insert(Value::Str(name), value)?;
        }
        Ok(Value::dict(dict))
    }

    /// Refuse arguments no parameter took.
    pub fn finish(self) -> R<()> {
        self.nothing_left()
    }

    /// The same before anything is done, for what changes its object.
    pub fn nothing_left(&self) -> R<()> {
        self.given_once()?;
        if !self.pos.as_slice().is_empty() {
            return Err(Exc::type_error(format!(
                "{}() takes fewer positional arguments",
                self.name
            )));
        }
        if let Some((name, _)) = self.kw.first() {
            return Err(Exc::type_error(format!(
                "{}() got an unexpected keyword argument '{name}'",
                self.name
            )));
        }
        Ok(())
    }
}

type Body = dyn Fn(&Ctx, Args) -> R;

/// A function value: a nested `def`, a lambda or a bound method.
#[derive(Clone)]
pub struct Func {
    pub name: Rc<str>,
    pub f: Rc<Body>,
    /// The attributes that it was given. A bound method takes none.
    pub(crate) given: Option<Given>,
}

type Given = Rc<RefCell<Vec<(Rc<str>, Value)>>>;

/// The name of what `functools.partial()` makes.
pub(crate) const PARTIAL: &str = "functools.partial";

impl Func {
    /// An attribute that it was given.
    pub(crate) fn given(&self, name: &str) -> Option<Value> {
        let given = self.given.as_ref()?.borrow();
        let found = given.iter().find(|(known, _)| **known == *name);
        found.map(|(_, value)| value.clone())
    }

    /// Whether an instance passes itself when it is asked for this attribute of
    /// its class. A partial function is an object, which nobody binds.
    pub(crate) fn is_bound(&self) -> bool {
        &*self.name != PARTIAL
    }
}

pub fn func(name: &str, f: impl Fn(&Ctx, Args) -> R + 'static) -> Value {
    Value::Func(Func {
        name: name.into(),
        f: Rc::new(f),
        given: Some(Rc::default()),
    })
}

/// A method of a value, bound to it.
pub(crate) fn bound(name: &str, f: impl Fn(&Ctx, Args) -> R + 'static) -> Value {
    Value::Func(Func {
        name: name.into(),
        f: Rc::new(f),
        given: None,
    })
}

/// A local variable that a nested function shares.
#[derive(Clone)]
pub struct Cell(Rc<RefCell<Value>>);

impl Cell {
    pub fn new(value: Value) -> Self {
        Self(Rc::new(RefCell::new(value)))
    }

    pub fn get(&self, name: &str) -> R {
        load(&self.0.borrow(), name)
    }

    pub fn set(&self, value: Value) {
        *self.0.borrow_mut() = value;
    }
}

pub fn unbound() -> Cell {
    Cell::new(Value::Unbound)
}

/// Read a local.
pub fn load(value: &Value, name: &str) -> R {
    match value {
        Value::Unbound => Err(Exc::new(
            "UnboundLocalError",
            format!(
                "cannot access local variable '{name}' where it is not associated with a value"
            ),
        )),
        value => Ok(value.clone()),
    }
}

/// `f(...)` for any callable value.
pub fn call(ctx: &Ctx, f: &Value, args: Args) -> R {
    match f {
        Value::Func(f) => (f.f)(ctx, args),
        Value::Builtin(name) => crate::builtins::call(ctx, name, args),
        Value::Class(class) => class::construct(ctx, class, args),
        Value::Instance(_) => match class::attr(ctx, f, "__call__")? {
            Some(f) => call(ctx, &f, args),
            None => Err(not_callable(f)),
        },
        Value::Env(env) => {
            let mut p = Params::new("__call__", args);
            let mut given = |name| -> R<_> { Ok(p.optional(name)?.filter(|v| !v.is_none())) };
            let (cr, user, context, su) = (
                given("cr")?,
                given("user")?,
                given("context")?,
                given("su")?,
            );
            p.finish()?;
            if cr.is_some() || context.is_some() {
                return Err(Exc::not_lowered("env() with a cursor or a context"));
            }
            let user = match user {
                None => None,
                Some(Value::Int(user)) => Some(user),
                Some(_) => return Err(Exc::not_lowered("env() with what is no id of a user")),
            };
            let su = su.map(|su| su.truthy());
            let env = crate::recordset::again(ctx, env, user, su);
            Ok(Value::Env(Rc::new(env)))
        }
        Value::ErrorClass(kinds) => {
            let kind = kinds.first().copied().unwrap_or_default();
            Ok(Value::Error(Rc::new(exception(kind, &args))))
        }
        // `Model(env, ids, prefetch_ids)`. What to read together with a record
        // is the host's to know.
        Value::Model(model) => match &*args.pos {
            [Value::Env(env), Value::Tuple(ids), _] if args.kw.is_empty() => {
                let ids = ids.iter().map(|id| match id {
                    Value::Int(id) => Ok(*id),
                    other => (ctx.host.number_of(model, other))
                        .ok_or_else(|| Exc::not_lowered(format!("a record {other:?} of a class"))),
                });
                let ids = ids.collect::<Result<Vec<_>, _>>()?;
                Ok(Value::records(model, ids, Rc::clone(env)))
            }
            _ => Err(Exc::not_lowered(format!("{model}() with these arguments"))),
        },
        other => Err(not_callable(other)),
    }
}

fn not_callable(value: &Value) -> Exc {
    Exc::type_error(format!("'{}' object is not callable", value.type_name()))
}

/// `raise value`.
pub fn raise(ctx: &Ctx, value: &Value) -> Exc {
    match value {
        Value::Error(e) => (**e).clone(),
        Value::ErrorClass(_) => match call(ctx, value, Args::new()) {
            Ok(Value::Error(e)) => (*e).clone(),
            Ok(_) => Exc::type_error("exceptions must derive from BaseException"),
            Err(e) => e,
        },
        _ => Exc::type_error("exceptions must derive from BaseException"),
    }
}

/// The model of records, for `super()` in a method that several models
/// inherit: what is below it depends on the model.
pub fn model_of(records: &Value) -> R<Rc<str>> {
    match records {
        Value::Records(records) => Ok(Rc::clone(&records.model)),
        other => Err(Exc::type_error(format!(
            "super() of {}, which is no record",
            other.type_name()
        ))),
    }
}

/// Whether the host has a part of the application, for a method of that part.
pub fn installed(ctx: &Ctx, part: &str) -> R<bool> {
    ctx.host.installed(part)
}

/// Refuse to keep a generator that goes on for as long as the program: it has
/// the program itself, so neither would ever end.
fn stays(value: &Value) -> R<()> {
    if crate::iter::goes_on(value) {
        return Err(Exc::not_lowered("a generator that is kept by its module"));
    }
    Ok(())
}

/// What a special method raised where nothing could say so belongs to who
/// calls, and not to the function or the `try` that begins.
pub fn pending() -> R<()> {
    settled(Ok(()))
}

/// How something ended, unless a special method raised before that where
/// nothing could say so.
pub fn settled<T>(result: R<T>) -> R<T> {
    match class::raised() {
        Some(e) => Err(e),
        None => result,
    }
}

/// The end of the function `frame`.
pub fn left(result: R, frame: &'static str) -> R {
    settled(result).map_err(|e| e.at(frame))
}

/// How the statements of a `try` were left.
#[derive(Debug)]
pub enum Flow {
    /// At their end.
    Next,
    Break,
    Continue,
    Return(Value),
}

/// `raise kind(...)`: the message is the first argument.
pub fn exception(kind: &str, args: &Args) -> Exc {
    Exc::new(
        kind,
        args.pos
            .first()
            .map_or_else(String::new, crate::format::str),
    )
}

/// The body of a function the compiler could not lower.
pub fn not_lowered(what: &str) -> R {
    Err(Exc::not_lowered(what))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_is_called_for_its_records() {
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), &[], 12);
        let model = Value::Model("shape".into());
        let env = || Args::new().pos(Value::Env(Rc::default()));
        let ids = Value::tuple(vec![Value::Int(3), Value::Int(1)]);
        let given = env().pos(ids.clone()).pos(ids.clone());
        let Ok(Value::Records(records)) = call(&ctx, &model, given) else {
            panic!("no records");
        };
        assert_eq!((&*records.model, &*records.ids), ("shape", &[3, 1][..]));
        // What Python would refuse, or what is no id, is named.
        for args in [
            env().pos(ids),
            env().pos(Value::tuple(vec![Value::None])).pos(Value::None),
        ] {
            let refused = call(&ctx, &model, args).err().unwrap();
            assert_eq!(&*refused.kind, crate::value::NOT_LOWERED);
        }
    }

    /// A host that knows what a function gave in another run.
    #[derive(Default)]
    struct Knows(RefCell<Vec<(&'static str, i64)>>);

    impl Host for Knows {
        fn field_type(&self, _: &str, _: &str) -> Option<crate::FieldType> {
            None
        }
        fn field(&self, _: &Ctx, _: &crate::Records, name: &str) -> R {
            Err(Exc::not_lowered(name))
        }
        fn remembered(&self, function: &'static str, _: &Value) -> R<Option<Value>> {
            Ok((function == "known").then_some(Value::Int(1)))
        }
        fn remembers(&self, function: &'static str, _: &Value, value: &Value) -> R<()> {
            let Value::Int(value) = value else {
                return Err(Exc::not_lowered("this"));
            };
            self.0.borrow_mut().push((function, *value));
            Ok(())
        }
    }

    #[test]
    fn a_host_can_say_what_a_function_gave() {
        let host = Rc::new(Knows::default());
        let ctx = Ctx::new(Rc::<Knows>::clone(&host), &[], 12);
        let made = RefCell::new(0);
        let ask = |function| {
            let make = || {
                *made.borrow_mut() += 1;
                Ok(Value::Int(2))
            };
            match ctx.remember((function, Value::str("key")), make) {
                Ok(Value::Int(value)) => value,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(
            [ask("known"), ask("known"), ask("new"), ask("new")],
            [1, 1, 2, 2]
        );
        // It is told once of what was made, and not of what it said itself.
        assert_eq!(
            (*made.borrow(), host.0.borrow().as_slice()),
            (1, &[("new", 2)][..])
        );
    }
}
