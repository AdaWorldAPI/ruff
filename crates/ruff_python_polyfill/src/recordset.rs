//! Odoo recordsets: the primitives of `BaseModel` that touch no database.

use std::rc::Rc;

use crate::call::{Args, Ctx, Params, call as call_value, func};
use crate::codebook::Name;
use crate::host::FieldType;
use crate::ops::{self, Op};
use crate::value::{Env, Exc, R, Records, Value};

/// Every method name [`call`] answers itself. Any other name goes to the
/// compiled methods, then to the host.
pub const NAMES: &[&str] = &[
    "browse",
    "concat",
    "ensure_one",
    "filtered",
    "grouped",
    "mapped",
    "sorted",
    "sudo",
    "union",
    "with_company",
    "with_context",
    "with_env",
    "with_user",
];

/// What [`attr`] answers besides fields and methods.
pub const ATTRIBUTES: &[&str] = &[
    "_fields",
    "_ids",
    "_name",
    "_origin",
    "_prefetch_ids",
    "_table",
    "env",
    "id",
    "ids",
    "pool",
];

pub(crate) fn with_ids(r: &Records, ids: Vec<i64>) -> Value {
    Value::records(&r.model, ids, Rc::clone(&r.env))
}

fn with_env(r: &Records, env: Env) -> Value {
    Value::records(&r.model, r.ids.to_vec(), Rc::new(env))
}

/// `env(user=user, su=su)`. Whoever becomes the superuser leaves the defaults
/// behind that the context has for new records.
pub(crate) fn again(ctx: &Ctx, env: &Env, user: Option<i64>, su: Option<bool>) -> Env {
    let mut out = env.clone();
    let default = |key: &Value| matches!(key, Value::Str(key) if key.starts_with("default_"));
    if su == Some(true) && !env.su && env.context.map.keys().any(|key| default(&key.0)) {
        let mut context = (*env.context).clone();
        context.map.retain(|key, _| !default(&key.0));
        out.context = Rc::new(context);
    }
    out.user = user.or(env.user);
    out.su = su.unwrap_or(user.is_none() && env.su);
    if !out.su {
        // The first user is always the superuser.
        out.su = match out.user {
            Some(user) => user == 1,
            None => matches!(ctx.host.env_attr(&out, "uid"), Ok(Value::Int(1))),
        };
    }
    out
}

pub(crate) fn singles(r: &Records) -> Vec<Value> {
    r.ids.iter().map(|id| with_ids(r, vec![*id])).collect()
}

fn dedup(ids: impl IntoIterator<Item = i64>) -> Vec<i64> {
    let mut seen = std::collections::HashSet::new();
    ids.into_iter().filter(|id| seen.insert(*id)).collect()
}

fn same_model(a: &Records, b: &Records) -> R<()> {
    if a.model == b.model {
        Ok(())
    } else {
        Err(Exc::type_error(format!(
            "inconsistent models in: {} and {}",
            a.model, b.model
        )))
    }
}

pub(crate) fn binary(op: Op, a: &Records, b: &Records) -> R<Option<Value>> {
    let ids = match op {
        Op::BitOr => dedup(a.ids.iter().chain(b.ids.iter()).copied()),
        Op::Add => a.ids.iter().chain(b.ids.iter()).copied().collect(),
        Op::BitAnd => dedup(a.ids.iter().copied().filter(|i| b.ids.contains(i))),
        Op::Sub => a
            .ids
            .iter()
            .copied()
            .filter(|i| !b.ids.contains(i))
            .collect(),
        _ => return Ok(None),
    };
    same_model(a, b)?;
    Ok(Some(with_ids(a, ids)))
}

pub(crate) fn contains(ctx: &Ctx, r: &Records, item: &Value) -> R<bool> {
    match item {
        Value::Records(one) => {
            same_model(r, one)?;
            // One record can be in it; none or several never are.
            Ok(matches!(&*one.ids, [id] if r.ids.contains(id)))
        }
        Value::Str(name) => Ok(ctx.host.field_type(&r.model, name).is_some()),
        _ => Err(Exc::type_error(
            "unsupported operand types in: in <recordset>",
        )),
    }
}

fn expected_singleton(r: &Records) -> Exc {
    Exc::new(
        "ValueError",
        format!(
            "Expected singleton: {}",
            crate::format::repr(&with_ids(r, r.ids.to_vec()))
        ),
    )
}

/// `records.id`: `False` for no record.
pub(crate) fn id(ctx: &Ctx, r: &Records) -> R {
    match &*r.ids {
        [] => Ok(Value::Bool(false)),
        [id] => shown_id(ctx, r, *id),
        _ => Err(expected_singleton(r)),
    }
}

/// The id of one record as Python has it.
fn shown_id(ctx: &Ctx, r: &Records, id: i64) -> R {
    let new = if id < 0 {
        ctx.host.new_id(ctx, &r.model, id)?
    } else {
        None
    };
    Ok(new.unwrap_or(Value::Int(id)))
}

/// Those that are stored, or stand for one that is.
fn origins(ctx: &Ctx, r: &Records) -> Vec<i64> {
    let ids = r.ids.iter();
    ids.filter_map(|id| ctx.host.origin(&r.model, *id))
        .collect()
}

/// A field of a recordset: a relation of several records is the union of
/// theirs, a scalar of none is the type's falsy value.
pub(crate) fn field(ctx: &Ctx, r: &Records, name: &str) -> R {
    if name == "id" {
        return id(ctx, r);
    }
    let Some(kind) = ctx.host.field_type(&r.model, name) else {
        return Err(Exc::new(
            "AttributeError",
            format!("'{}' object has no attribute '{name}'", r.model),
        ));
    };
    match (&kind, &*r.ids) {
        (_, [_]) => ctx.host.field(ctx, r, name),
        (FieldType::Relation(model), ids) => {
            let mut out = Vec::new();
            for id in ids {
                let Value::Records(one) = with_ids(r, vec![*id]) else {
                    continue;
                };
                match ctx.host.field(ctx, &one, name)? {
                    Value::Records(more) => out.extend(more.ids.iter().copied()),
                    other => {
                        return Err(Exc::type_error(format!(
                            "{}.{name} is a relation but read as {}",
                            r.model,
                            other.type_name()
                        )));
                    }
                }
            }
            Ok(Value::records(model, dedup(out), Rc::clone(&r.env)))
        }
        (FieldType::Int, []) => Ok(Value::Int(0)),
        (FieldType::Float, []) => Ok(Value::Float(0.0)),
        (FieldType::Scalar, []) => Ok(Value::Bool(false)),
        _ => Err(expected_singleton(r)),
    }
}

pub(crate) fn attr(ctx: &Ctx, r: &Rc<Records>, at: Name) -> R {
    let name = at.text();
    match name {
        "id" => return id(ctx, r),
        "ids" => {
            let ids = origins(ctx, r).into_iter().map(Value::Int);
            return Ok(Value::list(ids.collect()));
        }
        "env" => return Ok(Value::Env(Rc::clone(&r.env))),
        // Which records are fetched together is up to the host.
        "_ids" | "_prefetch_ids" => {
            let ids = r.ids.iter().map(|id| shown_id(ctx, r, *id));
            return Ok(Value::tuple(ids.collect::<R<_>>()?));
        }
        "_name" => return Ok(Value::Str(Rc::clone(&r.model))),
        "_table"
            if ctx.codebook.getter(r, at).is_none()
                && ctx.host.model_attr(&r.model, "_table").is_none() =>
        {
            return Ok(Value::str(r.model.replace('.', "_")));
        }
        // A stored record is its own origin.
        "_origin" if r.ids.iter().all(|id| *id > 0) => return Ok(Value::Records(Rc::clone(r))),
        "_origin" => return Ok(with_ids(r, origins(ctx, r))),
        "_fields" => {
            let names = ctx.host.field_names(&r.model);
            return Ok(Value::Fields(Rc::clone(&r.model), names));
        }
        "pool" => return ctx.host.env_attr(&r.env, "registry"),
        _ => {}
    }
    if ctx.codebook.method(r, at).is_some() || NAMES.contains(&name) {
        let bound = Rc::clone(r);
        return Ok(crate::call::bound(name, move |ctx, args| {
            call(ctx, &bound, at, args)
        }));
    }
    if let Some(value) = ctx.host.model_attr(&r.model, name) {
        return Ok(value);
    }
    if let Some(getter) = ctx.codebook.getter(r, at) {
        return (getter.f)(ctx, Args::new().pos(Value::Records(Rc::clone(r))));
    }
    field(ctx, r, name)
}

/// The values of a dotted path, as `mapped` reads it.
fn path(ctx: &Ctx, r: &Records, path: &str) -> R {
    let mut at = Value::records(&r.model, r.ids.to_vec(), Rc::clone(&r.env));
    for name in path.split('.') {
        let Value::Records(records) = &at else {
            return Err(Exc::type_error(format!(
                "mapped('{path}') continues after a scalar"
            )));
        };
        let relation = matches!(
            ctx.host.field_type(&records.model, name),
            Some(FieldType::Relation(_))
        );
        at = if relation {
            field(ctx, records, name)?
        } else {
            let mut values = Vec::with_capacity(records.ids.len());
            for one in singles(records) {
                values.push(ops::getitem(ctx, &one, &Value::str(name))?);
            }
            Value::list(values)
        };
    }
    Ok(at)
}

pub(crate) fn call(ctx: &Ctx, r: &Rc<Records>, at: impl Into<Name>, args: Args) -> R {
    let at = at.into();
    let name = at.text();
    if let Some(method) = ctx.codebook.method(r, at) {
        let mut all = Args::new().pos(Value::Records(Rc::clone(r)));
        all.pos.extend(args.pos);
        all.kw = args.kw;
        return (method.f)(ctx, all);
    }
    if let Some(getter) = ctx.codebook.getter(r, at) {
        let function = (getter.f)(ctx, Args::new().pos(Value::Records(Rc::clone(r))))?;
        return crate::call::call(ctx, &function, args);
    }
    if !NAMES.contains(&name) {
        return ctx.host.call(ctx, r, name, args);
    }
    native(ctx, r, name, args)
}

/// What records do by themselves, for one of [`NAMES`].
pub(crate) fn native(ctx: &Ctx, r: &Rc<Records>, name: &'static str, args: Args) -> R {
    let mut p = Params::new(name, args);
    let out = match name {
        "browse" => {
            let ids = match p.optional("ids")?.unwrap_or(Value::None) {
                Value::None | Value::Bool(false) => Vec::new(),
                Value::Int(0) => Vec::new(),
                Value::Int(i) => vec![i],
                // A `NewId` is false.
                one if ctx.host.number_of(&r.model, &one).is_some() => Vec::new(),
                many => crate::iter(&many)?
                    .collect()?
                    .iter()
                    .map(|v| match v {
                        Value::Int(i) => Ok(*i),
                        // `browse([False])`: one record that is none of the
                        // database, by the identifier the host has for it.
                        Value::Bool(false) => ctx.host.placeholder(ctx, r),
                        other => (ctx.host.number_of(&r.model, other))
                            .ok_or_else(|| Exc::type_error("browse() takes integers")),
                    })
                    .collect::<R<_>>()?,
            };
            with_ids(r, ids)
        }
        "ensure_one" => {
            if r.ids.len() != 1 {
                return Err(expected_singleton(r));
            }
            Value::Records(Rc::clone(r))
        }
        "union" | "concat" => {
            let mut ids = r.ids.to_vec();
            for more in crate::iter(&p.varargs())?.collect()? {
                let Value::Records(more) = &more else {
                    return Err(Exc::type_error("union() takes recordsets"));
                };
                same_model(r, more)?;
                ids.extend(more.ids.iter().copied());
            }
            with_ids(r, if name == "union" { dedup(ids) } else { ids })
        }
        "filtered" => {
            let by = p.required("func")?;
            let mut ids = Vec::new();
            for (id, one) in r.ids.iter().zip(singles(r)) {
                let keep = match (&by, &one) {
                    (Value::Str(name), Value::Records(one)) => {
                        path(ctx, one, name).map(|v| match v {
                            Value::List(l) => l.borrow().iter().any(Value::truthy),
                            v => v.truthy(),
                        })?
                    }
                    _ => call_value(ctx, &by, Args::new().pos(one))?.truthy(),
                };
                if keep {
                    ids.push(*id);
                }
            }
            with_ids(r, ids)
        }
        "mapped" => match p.required("func")? {
            Value::Str(name) if name.is_empty() => Value::Records(Rc::clone(r)),
            Value::Str(name) => path(ctx, r, &name)?,
            by if r.ids.is_empty() => {
                match call_value(ctx, &by, Args::new().pos(Value::Records(Rc::clone(r))))? {
                    v @ Value::Records(_) => v,
                    _ => Value::list(Vec::new()),
                }
            }
            by => {
                let mut values = Vec::with_capacity(r.ids.len());
                for one in singles(r) {
                    values.push(call_value(ctx, &by, Args::new().pos(one))?);
                }
                match &values[0] {
                    Value::Records(first) => {
                        let mut args = Args::new();
                        args.pos = values[1..].to_vec();
                        call(
                            ctx,
                            &Rc::new(Records {
                                ids: dedup(first.ids.iter().copied()).into(),
                                ..(**first).clone()
                            }),
                            "union",
                            args,
                        )?
                    }
                    _ => Value::list(values),
                }
            }
        },
        "grouped" => {
            let by = p.required("key")?;
            let mut groups: indexmap::IndexMap<crate::value::Key, Vec<i64>> =
                indexmap::IndexMap::new();
            for (id, one) in r.ids.iter().zip(singles(r)) {
                let key = match &by {
                    Value::Str(_) => ops::getitem(ctx, &one, &by)?,
                    by => call_value(ctx, by, Args::new().pos(one))?,
                };
                let key = crate::value::Key::new(key)?;
                groups.entry(key).or_default().push(*id);
            }
            let mut out = crate::value::Dict::default();
            for (key, ids) in groups {
                out.map.insert(key, with_ids(r, ids));
            }
            Value::dict(out)
        }
        "sorted" => {
            let key = p.optional("key")?.unwrap_or(Value::None);
            let reverse = p.optional("reverse")?.is_some_and(|v| v.truthy());
            let key = match key {
                Value::None => {
                    return Err(Exc::not_lowered("sorted() by the model's _order"));
                }
                Value::Str(name) if &*name == "id" => {
                    func("sorted key", |ctx, args| ops::attr(ctx, &args.pos[0], "id"))
                }
                Value::Str(name) if ctx.host.field_type(&r.model, &name).is_some() => {
                    func("sorted key", move |ctx, args| {
                        ops::getitem(ctx, &args.pos[0], &Value::Str(Rc::clone(&name)))
                    })
                }
                Value::Str(name) => {
                    return Err(Exc::not_lowered(format!("sorted('{name}')")));
                }
                key => key,
            };
            let sorted = crate::builtins::sort(ctx, singles(r), &key, reverse)?;
            let ids = sorted
                .iter()
                .filter_map(|v| match v {
                    Value::Records(one) => one.ids.first().copied(),
                    _ => None,
                })
                .collect();
            with_ids(r, ids)
        }
        "sudo" => {
            let su = p.optional("flag")?.is_none_or(|v| v.truthy());
            if su == r.env.su {
                p.finish()?;
                return Ok(Value::Records(Rc::clone(r)));
            }
            with_env(r, again(ctx, &r.env, None, Some(su)))
        }
        "with_context" => {
            let base = p.positional_only().filter(|ctx| !ctx.is_none());
            let base = base.unwrap_or_else(|| Value::FrozenDict(Rc::clone(&r.env.context)));
            let mut context = crate::value::Dict::default();
            ops::update(&mut context, &base)?;
            ops::update(&mut context, &p.kwargs()?)?;
            // A new context keeps the companies unless it names its own.
            let companies = Value::str("allowed_company_ids");
            if let (None, Some(kept)) = (context.get(&companies), r.env.context.get(&companies)) {
                context.insert(companies, kept.clone())?;
            }
            with_env(
                r,
                Env {
                    context: Rc::new(context),
                    ..(*r.env).clone()
                },
            )
        }
        "with_user" => {
            let user = match p.required("user")? {
                user if !user.truthy() => {
                    p.finish()?;
                    return Ok(Value::Records(Rc::clone(r)));
                }
                Value::Int(user) => user,
                Value::Records(user) if user.ids.len() == 1 => user.ids[0],
                _ => return Err(Exc::type_error("with_user() takes a user")),
            };
            with_env(r, again(ctx, &r.env, Some(user), Some(false)))
        }
        "with_company" => {
            let company = p.required("company")?;
            let company = match &company {
                falsy if !falsy.truthy() => None,
                // The host's own number, also of one that is not stored.
                Value::Records(c) => match &*c.ids {
                    [company] => Some(Value::Int(*company)),
                    _ => return Err(expected_singleton(c)),
                },
                other => Some(crate::builtins::call(
                    ctx,
                    "int",
                    Args::new().pos(other.clone()),
                )?),
            };
            match company {
                Some(Value::Int(company)) => with_env(
                    r,
                    Env {
                        company: Some(company),
                        ..(*r.env).clone()
                    },
                ),
                _ => Value::Records(Rc::clone(r)),
            }
        }
        "with_env" => match p.required("env")? {
            Value::Env(env) => with_env(r, (*env).clone()),
            _ => return Err(Exc::type_error("with_env() takes an environment")),
        },
        _ => return Err(Exc::not_lowered(name)),
    };
    p.finish()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::{attr, contains};
    use crate::{Args, Ctx, Env, Exc, FieldType, Host, MemoryHost, R, Records, Value};

    /// A host that knows by which field a model is called.
    struct Named;

    impl Host for Named {
        fn field_type(&self, _: &str, _: &str) -> Option<FieldType> {
            None
        }

        fn field(&self, _: &Ctx, _: &Records, name: &str) -> R {
            Err(Exc::not_lowered(name))
        }

        fn model_attr(&self, model: &str, name: &str) -> Option<Value> {
            (model == "m").then(|| match name {
                "_rec_name" => Some(Value::str("title")),
                "_table" => Some(Value::str("titles")),
                _ => None,
            })?
        }

        fn has_model(&self, model: &str) -> R<bool> {
            Ok(model == "m")
        }
    }

    /// A model is in an environment when the host has it, whatever the host
    /// says of its attributes.
    #[test]
    fn a_model_is_in_an_environment() {
        let ctx = Ctx::new(Rc::new(Named), &[], 12);
        let env = Value::Env(Rc::default());
        let has = |model| crate::ops::contains(&ctx, &env, &Value::str(model)).unwrap();
        assert!(has("m") && !has("n"));
        let get = |args| crate::ops::call_method(&ctx, &env, "get", args).unwrap();
        assert!(
            matches!(get(Args::new().pos(Value::str("m"))), Value::Records(r) if r.ids.is_empty())
        );
        assert!(get(Args::new().pos(Value::str("n"))).is_none());
        let other = Args::new().pos(Value::str("n")).pos(Value::Int(1));
        assert!(get(other).py_eq(&Value::Int(1)));
    }

    /// A record that is not stored has the id that the host has for it, and is
    /// found by it; what it stands for is its origin.
    #[test]
    fn an_id_may_be_an_object() {
        struct New;
        impl Host for New {
            fn field_type(&self, _: &str, _: &str) -> Option<FieldType> {
                None
            }

            fn field(&self, _: &Ctx, _: &Records, name: &str) -> R {
                Err(Exc::not_lowered(name))
            }

            fn new_id(&self, _: &Ctx, _: &str, id: i64) -> R<Option<Value>> {
                Ok(Some(Value::str(format!("new {id}"))))
            }

            fn number_of(&self, _: &str, id: &Value) -> Option<i64> {
                match id {
                    Value::Str(id) => id.strip_prefix("new ")?.parse().ok(),
                    _ => None,
                }
            }

            fn origin(&self, _: &str, id: i64) -> Option<i64> {
                // -1 stands for no other, -2 for 20.
                Some(if id > 0 { id } else { id * -10 }).filter(|id| *id != 10)
            }
        }
        let ctx = Ctx::new(Rc::new(New), &[], 12);
        let env = Rc::new(Env::default());
        let some = Value::records("m", vec![3, -1, -2], env);
        let read = |of: &Value, name| crate::ops::attr(&ctx, of, name).unwrap();
        let shown = |of: &Value, name| crate::format::repr(&read(of, name));
        assert_eq!(shown(&some, "_ids"), "(3, 'new -1', 'new -2')");
        assert_eq!(shown(&some, "ids"), "[3, 20]");
        assert_eq!(shown(&read(&some, "_origin"), "ids"), "[3, 20]");
        let browse = |ids| {
            let given = crate::Args::new().pos(ids);
            crate::ops::call_method(&ctx, &some, "browse", given)
        };
        let found = browse(read(&some, "_ids")).unwrap();
        assert!(found.py_eq(&some));
        // An environment has the company by the host's number.
        let company = browse(Value::list(vec![Value::str("new -2")])).unwrap();
        let given = crate::Args::new().pos(company);
        let within = crate::ops::call_method(&ctx, &some, "with_company", given).unwrap();
        assert!(matches!(&within, Value::Records(r) if r.env.company == Some(-2)));
        // One alone is false, and one that nobody knows is none.
        assert!(!browse(Value::str("new -1")).unwrap().truthy());
        assert!(browse(Value::list(vec![Value::str("old")])).is_err());
    }

    #[test]
    fn a_model_has_attributes_from_the_host() {
        const fn method(model: &'static str) -> crate::Method {
            crate::Method {
                model,
                name: "_rec_name@get",
                f: |_, _| Ok(Value::str("own")),
            }
        }
        const METHODS: &[crate::Method] = &[method("m"), method("own")];
        let ctx = Ctx::new(Rc::new(Named), METHODS, 12);
        // Of a model without a record as well.
        let none = |model| Value::records(model, vec![], Rc::new(Env::default()));
        let read = |model| {
            let Value::Records(none) = none(model) else {
                panic!("no records");
            };
            attr(&ctx, &none, "_rec_name".into()).map(|name| crate::format::str(&name))
        };
        // What the framework made of it comes before what the class says.
        assert_eq!(read("m"), Ok("title".into()));
        assert_eq!(read("own"), Ok("own".into()));
        assert_eq!(&*read("n").unwrap_err().kind, "AttributeError");
        for (model, table) in [("m", "titles"), ("own.er", "own_er")] {
            let Value::Records(none) = none(model) else {
                panic!("no records");
            };
            assert_eq!(
                attr(&ctx, &none, "_table".into()).map(|t| crate::format::str(&t)),
                Ok(table.into())
            );
        }
        // By a name that only the run knows it is the same.
        for (model, expected) in [("m", "title"), ("own", "own"), ("n", "none")] {
            let args = crate::Args::new()
                .pos(none(model))
                .pos(Value::str("_rec_name"));
            let has = crate::builtins::call(&ctx, "hasattr", args.clone()).unwrap();
            assert_eq!(has.truthy(), model != "n");
            let named = crate::builtins::call(&ctx, "getattr", args.pos(Value::str("none")));
            assert_eq!(crate::format::str(&named.unwrap()), expected);
        }
    }

    #[test]
    fn only_one_record_can_be_in_a_recordset() {
        let ctx = Ctx::new(Rc::new(MemoryHost::default()), &[], 12);
        let records = |model, ids| Value::records(model, ids, Rc::new(Env::default()));
        let Value::Records(all) = records("m", vec![1, 2]) else {
            panic!("no records");
        };
        let has = |item| contains(&ctx, &all, &item);
        assert!(has(records("m", vec![2])).unwrap());
        for ids in [vec![], vec![3], vec![1, 2]] {
            assert!(!has(records("m", ids)).unwrap());
        }
        assert_eq!(&*has(records("n", vec![1])).unwrap_err().kind, "TypeError");
    }

    /// Fields `a` and `b`, and what is written to them.
    #[derive(Default)]
    struct Written(std::cell::RefCell<Vec<String>>);

    impl Host for Written {
        fn field_type(&self, _: &str, name: &str) -> Option<FieldType> {
            ["a", "b"].contains(&name).then_some(FieldType::Scalar)
        }

        fn field(&self, _: &Ctx, _: &Records, name: &str) -> R {
            Err(Exc::not_lowered(name))
        }

        fn field_names(&self, model: &str) -> Option<Rc<[Rc<str>]>> {
            (model == "m").then(|| ["id", "a", "b"].map(Rc::from).into())
        }

        fn set_field(&self, _: &Ctx, records: &Records, name: &str, _: Value) -> R<()> {
            let what = format!("{name} of {:?}", records.ids);
            self.0.borrow_mut().push(what);
            Ok(())
        }
    }

    #[test]
    fn all_records_are_assigned_at_once() {
        let host = Rc::new(Written::default());
        let ctx = Ctx::new(Rc::clone(&host) as Rc<dyn Host>, &[], 12);
        for ids in [vec![], vec![1, 2]] {
            let records = Value::records("m", ids, Rc::new(Env::default()));
            crate::ops::setattr(&ctx, &records, "a", Value::Int(1)).unwrap();
        }
        assert_eq!(*host.0.borrow(), ["a of [1, 2]"]);
    }

    #[test]
    fn fields_are_asked_for_by_name() {
        let ctx = Ctx::new(Rc::new(Written::default()), &[], 12);
        let records = Value::records("m", vec![], Rc::new(Env::default()));
        let fields = crate::ops::attr(&ctx, &records, "_fields").unwrap();
        let get = |args| crate::ops::call_method(&ctx, &fields, "get", args).unwrap();
        for name in ["a", "id"] {
            assert!(
                matches!(get(crate::Args::new().pos(Value::str(name))), Value::Field(f) if *f.1 == *name)
            );
        }
        assert!(get(crate::Args::new().pos(Value::str("c"))).is_none());
        let args = crate::Args::new().pos(Value::str("c")).pos(Value::Int(0));
        assert!(get(args).py_eq(&Value::Int(0)));
    }

    #[test]
    fn the_fields_of_a_model_are_listed_where_the_host_lists_them() {
        let ctx = Ctx::new(Rc::new(Written::default()), &[], 12);
        let fields = |model| {
            let records = Value::records(model, vec![], Rc::new(Env::default()));
            crate::ops::attr(&ctx, &records, "_fields").unwrap()
        };
        let shown = |value: &Value| crate::format::repr(value);
        let names = crate::iter(&fields("m")).unwrap().collect().unwrap();
        assert_eq!(shown(&Value::list(names)), "['id', 'a', 'b']");
        let all = |part| crate::ops::call_method(&ctx, &fields("m"), part, crate::Args::new());
        let keys = all("keys").unwrap();
        assert_eq!(shown(&keys), "dict_keys(['id', 'a', 'b'])");
        // As any keys of a dictionary, they are taken from a set.
        let some = [Value::str("a"), Value::str("c")];
        let some = Value::set(crate::Set::collect(some).unwrap());
        let left = crate::ops::binary(crate::ops::Op::Sub, &some, &keys).unwrap();
        assert_eq!(shown(&left), "{'c'}");
        let listed = |part| crate::iter(&all(part).unwrap()).unwrap().collect().unwrap();
        let items = listed("items");
        let is = |item: &Value, name: &str| match item {
            Value::Tuple(pair) => {
                pair[0].py_eq(&Value::str(name))
                    && matches!(&pair[1], Value::Field(f) if *f.1 == *name)
            }
            _ => false,
        };
        assert!(items.len() == 3 && is(&items[0], "id") && is(&items[2], "b"));
        assert!(matches!(&listed("values")[1], Value::Field(f) if &*f.1 == "a"));
        // Of another model the host says nothing, and nothing is made up.
        let unknown = crate::iter(&fields("n")).map(|_| ()).unwrap_err();
        assert_eq!(&*unknown.kind, "NotLoweredError");
        let unknown = crate::ops::call_method(&ctx, &fields("n"), "items", crate::Args::new());
        assert_eq!(&*unknown.unwrap_err().kind, "NotLoweredError");
    }

    #[test]
    fn a_record_that_is_none_of_the_database_is_browsed() {
        let ctx = Ctx::new(Rc::new(Written::default()), &[], 12);
        let records = Value::records("m", vec![7], Rc::new(Env::default()));
        let browse = |ids| {
            let args = crate::Args::new().pos(Value::list(ids));
            crate::ops::call_method(&ctx, &records, "browse", args)
        };
        let Value::Records(none) = browse(vec![Value::Bool(false)]).unwrap() else {
            panic!("no records");
        };
        assert_eq!(*none.ids, [0]);
        assert_eq!(
            &*browse(vec![Value::Bool(true)]).unwrap_err().kind,
            "TypeError"
        );
    }

    #[test]
    fn records_of_another_user() {
        let ctx = Ctx::new(Rc::new(Named), &[], 12);
        let env = Env {
            su: true,
            ..Env::default()
        };
        let records = Value::records("m", vec![3], Rc::new(env));
        let of = |user| {
            let args = crate::Args::new().pos(user);
            match crate::ops::call_method(&ctx, &records, "with_user", args).unwrap() {
                Value::Records(r) => (r.env.user, r.env.su),
                other => panic!("{other:?}"),
            }
        };
        let user = Value::records("res.users", vec![7], Rc::default());
        assert_eq!(of(user), (Some(7), false));
        assert_eq!(of(Value::Int(1)), (Some(1), true));
        assert_eq!(of(Value::Bool(false)), (None, true));
        let two = crate::Args::new()
            .pos(Value::Bool(false))
            .pos(Value::Int(7));
        let error = crate::ops::call_method(&ctx, &records, "with_user", two)
            .err()
            .unwrap();
        assert_eq!(&*error.kind, "TypeError");
    }

    /// Who becomes the superuser has no defaults for new records any more.
    #[test]
    fn an_environment_of_the_superuser() {
        let ctx = Ctx::new(Rc::new(Named), &[], 12);
        let mut context = crate::Dict::default();
        for key in ["default_name", "lang"] {
            context.insert(Value::str(key), Value::Int(1)).unwrap();
        }
        let env = Rc::new(Env {
            user: Some(7),
            context: Rc::new(context),
            ..Env::default()
        });
        let seen = |env: &Env| (env.user, env.su, env.context.map.len());
        let by_name = |name: &str, value| crate::Args::new().kw(name, value);
        let called = |env: &Rc<Env>, args| {
            let made = crate::call::call(&ctx, &Value::Env(Rc::clone(env)), args)?;
            let Value::Env(env) = made else {
                panic!("{made:?}")
            };
            crate::R::Ok(env)
        };
        let above = called(&env, by_name("su", Value::Bool(true))).unwrap();
        assert_eq!(seen(&above), (Some(7), true, 1));
        let partial = by_name("su", Value::Bool(true)).pos(Value::Env(Rc::clone(&env)));
        let partial = crate::builtins::call(&ctx, "functools.partial", partial).unwrap();
        let Ok(Value::Env(later)) = crate::call::call(&ctx, &partial, crate::Args::new()) else {
            panic!("no environment");
        };
        assert_eq!(seen(&later), (Some(7), true, 1));
        let same = called(&env, crate::Args::new()).unwrap();
        assert_eq!(seen(&same), (Some(7), false, 2));
        let first = called(&env, by_name("user", Value::Int(1))).unwrap();
        assert_eq!(seen(&first), (Some(1), true, 2));
        let below = called(&first, by_name("su", Value::Bool(false))).unwrap();
        assert!(below.su);
        let refused = called(
            &env,
            by_name("context", Value::dict(crate::Dict::default())),
        );
        assert_eq!(&*refused.unwrap_err().kind, crate::value::NOT_LOWERED);

        let records = Value::records("m", vec![3], env);
        let sudo = crate::ops::call_method(&ctx, &records, "sudo", crate::Args::new());
        let Ok(Value::Records(sudo)) = sudo else {
            panic!("no records");
        };
        assert_eq!(seen(&sudo.env), (Some(7), true, 1));
    }
}
