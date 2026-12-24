//! Odoo's `Domain`: a condition on records, combined from others.

use std::rc::Rc;

use crate::call::Params;
use crate::iter::Part;
use crate::ops::Op;
use crate::value::{Dict, Exc, R, Value};

/// A condition on records. Two joined conditions of the same kind are one.
#[derive(Debug, Clone)]
pub enum Domain {
    Bool(bool),
    /// A field or a path to one, an operator and a value.
    Leaf(Rc<str>, Rc<str>, Value),
    Not(Rc<Domain>),
    And(Vec<Rc<Domain>>),
    Or(Vec<Rc<Domain>>),
}

/// The operators that `not` turns into each other.
const NEGATIVE: &[(&str, &str)] = &[
    ("not any", "any"),
    ("not any!", "any!"),
    ("not in", "in"),
    ("not like", "like"),
    ("not ilike", "ilike"),
    ("not =like", "=like"),
    ("not =ilike", "=ilike"),
    ("!=", "="),
    ("<>", "="),
];

const OTHERS: &[&str] = &["<", ">", "<=", ">=", "=?", "child_of", "parent_of", "=="];

fn invalid(message: impl Into<String>) -> Exc {
    Exc::new("ValueError", message)
}

impl Domain {
    /// `Domain(field, operator, value)`.
    fn leaf(field: Rc<str>, operator: &str, value: Value) -> R<Self> {
        let operator = operator.to_lowercase();
        let shown = || {
            let leaf = [
                Value::Str(Rc::clone(&field)),
                Value::str(&*operator),
                value.clone(),
            ];
            crate::format::repr(&Value::tuple(leaf.into()))
        };
        if field.is_empty() {
            return Err(Exc::type_error(format!(
                "Empty field name in condition {}",
                shown()
            )));
        }
        let known = NEGATIVE.iter().any(|(a, b)| [*a, *b].contains(&&*operator))
            || OTHERS.contains(&&*operator);
        if !known {
            return Err(invalid(format!(
                "Invalid operator in condition {}",
                shown()
            )));
        }
        let value = match value {
            Value::None => Value::Bool(false),
            Value::Records(r) => Value::list(r.ids.iter().map(|id| Value::Int(*id)).collect()),
            value => value,
        };
        Ok(Self::Leaf(field, operator.into(), value))
    }

    /// `Domain(*args)`. A list may use the operators with `!` only when it is
    /// `internal`, and then so may the lists in it.
    fn new(args: &[Value], internal: bool) -> R<Rc<Self>> {
        match args {
            [Value::Domain(domain)] => Ok(Rc::clone(domain)),
            [Value::Bool(b)] => Ok(Rc::new(Self::Bool(*b))),
            [Value::Builtin("NotImplemented")] => Err(Exc::new("NotImplementedError", "")),
            [list @ (Value::List(_) | Value::Tuple(_))] => Self::parse(list, internal),
            [Value::Str(field), Value::Str(operator), value] => {
                Self::leaf(Rc::clone(field), operator, value.clone()).map(Rc::new)
            }
            // `(1, "=", 1)` and `(0, "=", 1)`, and whatever equals them.
            [constant, Value::Str(operator), one]
                if &**operator == "="
                    && one.py_eq(&Value::Int(1))
                    && [0, 1].iter().any(|n| constant.py_eq(&Value::Int(*n))) =>
            {
                Ok(Rc::new(Self::Bool(constant.py_eq(&Value::Int(1)))))
            }
            args => {
                let args = crate::format::repr(&Value::tuple(args.to_vec()));
                Err(Exc::type_error(format!(
                    "Domain() invalid arguments: {args}"
                )))
            }
        }
    }

    /// A list in which an operator comes before what it joins.
    fn parse(list: &Value, internal: bool) -> R<Rc<Self>> {
        let malformed = || {
            invalid(format!(
                "Domain() malformed domain {}",
                crate::format::repr(list)
            ))
        };
        let refused = |item: &Value| {
            let item = crate::format::repr(item);
            invalid(format!("Domain() invalid item in domain: {item}"))
        };
        let mut stack: Vec<Rc<Self>> = Vec::new();
        for item in crate::iter(list)?.collect()?.iter().rev() {
            let part = match item {
                Value::Str(operator) => {
                    let mut next = || stack.pop().ok_or_else(malformed);
                    match &**operator {
                        "&" => Self::all([Ok(next()?), Ok(next()?)])?,
                        "|" => Self::any([Ok(next()?), Ok(next()?)])?,
                        "!" => next()?.negated(),
                        _ => return Err(refused(item)),
                    }
                }
                Value::Domain(domain) => Rc::clone(domain),
                Value::Tuple(_) | Value::List(_) => {
                    let mut parts = crate::iter(item)?.collect()?;
                    if let [_, Value::Str(operator), value] = &mut *parts {
                        let operator = operator.to_lowercase();
                        let within = operator.trim_end_matches('!');
                        if !internal && operator != within {
                            return Err(refused(item));
                        }
                        let is_list = matches!(value, Value::List(_) | Value::Tuple(_));
                        if internal && is_list && matches!(within, "any" | "not any") {
                            *value = Value::Domain(Self::parse(value, internal)?);
                        }
                    } else {
                        return Err(refused(item));
                    }
                    Self::new(&parts, internal)?
                }
                _ => return Err(refused(item)),
            };
            stack.push(part);
        }
        stack.reverse();
        Self::all(stack.into_iter().map(Ok))
    }

    /// What decides the result is the last that is looked at.
    fn joined(
        parts: impl IntoIterator<Item = R<Rc<Self>>>,
        zero: bool,
        of: fn(&Self) -> Option<&Vec<Rc<Self>>>,
        make: fn(Vec<Rc<Self>>) -> Self,
    ) -> R<Rc<Self>> {
        let mut out = Vec::new();
        for part in parts {
            let part = part?;
            match (&*part, of(&part)) {
                (Self::Bool(b), _) if *b == zero => {}
                (Self::Bool(_), _) => return Ok(part),
                (_, Some(own)) => out.extend(own.iter().cloned()),
                _ => out.push(part),
            }
        }
        Ok(match out.len() {
            0 => Rc::new(Self::Bool(zero)),
            1 => out.remove(0),
            _ => Rc::new(make(out)),
        })
    }

    /// `Domain.AND(parts)`.
    pub fn all(parts: impl IntoIterator<Item = R<Rc<Self>>>) -> R<Rc<Self>> {
        fn own(part: &Domain) -> Option<&Vec<Rc<Domain>>> {
            match part {
                Domain::And(own) => Some(own),
                _ => None,
            }
        }
        Self::joined(parts, true, own, Self::And)
    }

    /// `Domain.OR(parts)`.
    pub fn any(parts: impl IntoIterator<Item = R<Rc<Self>>>) -> R<Rc<Self>> {
        fn own(part: &Domain) -> Option<&Vec<Rc<Domain>>> {
            match part {
                Domain::Or(own) => Some(own),
                _ => None,
            }
        }
        Self::joined(parts, false, own, Self::Or)
    }

    /// `~domain`.
    pub fn negated(self: Rc<Self>) -> Rc<Self> {
        let each = |parts: &[Rc<Self>]| parts.iter().map(|p| Rc::clone(p).negated()).collect();
        let other = |operator: &str| {
            let to = NEGATIVE.iter().find(|(not, _)| *not == operator);
            // Of two that negate to one, that one negates to the first.
            let from = NEGATIVE.iter().find(|(_, plain)| *plain == operator);
            to.map(|(_, plain)| *plain).or(from.map(|(not, _)| *not))
        };
        match &*self {
            Self::Bool(b) => Rc::new(Self::Bool(!b)),
            Self::Not(child) => Rc::clone(child),
            Self::And(parts) => Rc::new(Self::Or(each(parts))),
            Self::Or(parts) => Rc::new(Self::And(each(parts))),
            Self::Leaf(field, operator, value) => match other(operator) {
                Some(other) if !field.contains('.') => {
                    Rc::new(Self::Leaf(Rc::clone(field), other.into(), value.clone()))
                }
                _ => Rc::new(Self::Not(self)),
            },
        }
    }

    /// As the list that [`Domain::parse`] takes.
    pub fn items(&self) -> Vec<Value> {
        let joined = |operator: &str, parts: &[Rc<Self>]| {
            let operators = std::iter::repeat_n(Value::str(operator), parts.len() - 1);
            operators
                .chain(parts.iter().flat_map(|part| part.items()))
                .collect()
        };
        match self {
            Self::Bool(b) => vec![Value::tuple(vec![
                Value::Int((*b).into()),
                Value::str("="),
                Value::Int(1),
            ])],
            Self::Leaf(field, operator, value) => {
                let value = match value {
                    Value::Domain(of) => Value::list(of.items()),
                    Value::List(_)
                    | Value::Tuple(_)
                    | Value::Set(_)
                    | Value::FrozenSet(_)
                    | Value::View(_, Part::Keys | Part::Items) => {
                        let items = crate::iter(value).and_then(crate::Iter::collect);
                        items.map_or_else(|_| value.clone(), Value::list)
                    }
                    value => value.clone(),
                };
                vec![Value::tuple(vec![
                    Value::Str(Rc::clone(field)),
                    Value::Str(Rc::clone(operator)),
                    value,
                ])]
            }
            Self::Not(child) => std::iter::once(Value::str("!"))
                .chain(child.items())
                .collect(),
            Self::And(parts) => joined("&", parts),
            Self::Or(parts) => joined("|", parts),
        }
    }

    pub(crate) fn is_true(&self) -> bool {
        matches!(self, Self::Bool(true))
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        let each = |a: &[Rc<Self>], b: &[Rc<Self>]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.same(b))
        };
        match (self, other) {
            // Whatever is in it, as a NaN.
            _ if std::ptr::eq(self, other) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Leaf(field, operator, value), Self::Leaf(of, by, other)) => {
                (field, operator) == (of, by)
                    && match (value, other) {
                        // Each kind of view is a class of its own.
                        (Value::View(_, a), Value::View(_, b)) => a == b,
                        _ => value.type_name() == other.type_name(),
                    }
                    && value.py_eq(other)
            }
            (Self::Not(a), Self::Not(b)) => a.same(b),
            (Self::And(a), Self::And(b)) | (Self::Or(a), Self::Or(b)) => each(a, b),
            _ => false,
        }
    }
}

/// `a op b` where one of them is a domain.
pub(crate) fn binary(op: Op, a: &Value, b: &Value) -> R<Option<Value>> {
    let pair = |a: &Rc<Domain>, b: &Rc<Domain>| [Ok(Rc::clone(a)), Ok(Rc::clone(b))];
    Ok(Some(match (op, a, b) {
        (Op::BitAnd | Op::Add, Value::Domain(a), Value::Domain(b)) => {
            Value::Domain(Domain::all(pair(a, b))?)
        }
        (Op::BitOr, Value::Domain(a), Value::Domain(b)) => Value::Domain(Domain::any(pair(a, b))?),
        (Op::Add, Value::Domain(a), Value::List(b)) => Value::list(
            a.items()
                .into_iter()
                .chain(b.borrow().iter().cloned())
                .collect(),
        ),
        (Op::Add, Value::List(a), Value::Domain(b)) => {
            Value::list(a.borrow().iter().cloned().chain(b.items()).collect())
        }
        _ => return Ok(None),
    }))
}

pub(crate) fn constant(name: &str) -> R<Option<Value>> {
    Ok(Some(match name {
        "odoo.Domain.TRUE" => Value::Domain(Rc::new(Domain::Bool(true))),
        "odoo.Domain.FALSE" => Value::Domain(Rc::new(Domain::Bool(false))),
        "odoo.Domain.NEGATIVE_OPERATORS" => {
            let mut all = Dict::default();
            for (not, plain) in NEGATIVE {
                all.insert(Value::str(*not), Value::str(*plain))?;
            }
            Value::FrozenDict(Rc::new(all))
        }
        _ => return Ok(None),
    }))
}

/// The builtins of this module; `None` for a name that is none of them.
pub(crate) fn call(name: &str, p: &mut Params) -> R<Option<Value>> {
    let each = |parts: &Value| -> R<_> {
        let mut parts = crate::iter(parts)?;
        Ok(std::iter::from_fn(move || {
            let part = parts.next().transpose()?;
            Some(part.and_then(|part| Domain::new(&[part], false)))
        }))
    };
    Ok(Some(Value::Domain(match name {
        "odoo.Domain" => {
            let internal = p.keyword_only("internal").is_some_and(|v| v.truthy());
            let args = crate::iter(&p.varargs())?.collect()?;
            Domain::new(&args, internal)?
        }
        "odoo.Domain.AND" => Domain::all(each(&p.required("items")?)?)?,
        "odoo.Domain.OR" => Domain::any(each(&p.required("items")?)?)?,
        _ => return Ok(None),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Args, Ctx, MemoryHost, builtins, ops};

    fn leaf(field: &str, operator: &str, value: Value) -> Value {
        Value::tuple(vec![Value::str(field), Value::str(operator), value])
    }

    /// The expected texts are what Odoo 19 gives for the same expressions.
    #[test]
    fn conditions_combine() {
        let ctx = Ctx::new(Rc::new(MemoryHost::default()), &[], 12);
        let run = |name, args: Vec<Value>| {
            let args = args.into_iter().fold(Args::new(), Args::pos);
            builtins::call(&ctx, name, args)
        };
        let of = |field: &str, operator: &str, value| {
            let args = vec![Value::str(field), Value::str(operator), value];
            run("odoo.Domain", args).unwrap()
        };
        let parse = |items: Vec<Value>| run("odoo.Domain", vec![Value::list(items)]);
        let show = crate::format::repr;
        let and = |a: &Value, b: &Value| ops::binary(Op::BitAnd, a, b).unwrap();
        let or = |a: &Value, b: &Value| ops::binary(Op::BitOr, a, b).unwrap();
        let not = |a: &Value| ops::invert(a).unwrap();
        let constant = |name| builtins::constant(name).unwrap();
        let (one, no) = (Value::Int(1), Value::Bool(false));
        let a = of("a", "=", one.clone());
        let b = of("b.c", "!=", no.clone());
        let c = of("d", "<", Value::Int(3));
        let (all, none) = (constant("odoo.Domain.TRUE"), constant("odoo.Domain.FALSE"));
        let of_list = parse(vec![
            leaf("a", "=", one.clone()),
            Value::str("|"),
            leaf("b.c", "!=", no),
            leaf("d", "<", Value::Int(3)),
        ]);
        let z = Value::list(vec![leaf("z", "=", one.clone())]);
        for (domain, expected) in [
            (and(&a, &b), "['&', ('a', '=', 1), ('b.c', '!=', False)]"),
            (
                or(&a, &and(&b, &c)),
                "['|', ('a', '=', 1), '&', ('b.c', '!=', False), ('d', '<', 3)]",
            ),
            (
                or(&or(&a, &b), &c),
                "['|', '|', ('a', '=', 1), ('b.c', '!=', False), ('d', '<', 3)]",
            ),
            (
                of_list.unwrap(),
                "['&', ('a', '=', 1), '|', ('b.c', '!=', False), ('d', '<', 3)]",
            ),
            (
                not(&and(&a, &b)),
                "['|', ('a', '!=', 1), '!', ('b.c', '!=', False)]",
            ),
            (
                not(&or(&a, &c)),
                "['&', ('a', '!=', 1), '!', ('d', '<', 3)]",
            ),
            (not(&not(&c)), "[('d', '<', 3)]"),
            (
                parse(vec![Value::str("!"), leaf("a", "=", one.clone())]).unwrap(),
                "[('a', '!=', 1)]",
            ),
            (and(&all, &a), "[('a', '=', 1)]"),
            (and(&none, &a), "[(0, '=', 1)]"),
            (or(&all, &a), "[(1, '=', 1)]"),
            (or(&none, &a), "[('a', '=', 1)]"),
            (parse(Vec::new()).unwrap(), "[(1, '=', 1)]"),
            (
                run("odoo.Domain.OR", vec![Value::list(Vec::new())]).unwrap(),
                "[(0, '=', 1)]",
            ),
            (
                run(
                    "odoo.Domain.AND",
                    vec![Value::list(vec![z.clone(), b.clone()])],
                )
                .unwrap(),
                "['&', ('z', '=', 1), ('b.c', '!=', False)]",
            ),
            (
                of("a", "in", Value::tuple(vec![one.clone(), Value::Int(2)])),
                "[('a', 'in', [1, 2])]",
            ),
            (of("a", "any", b), "[('a', 'any', [('b.c', '!=', False)])]"),
            (of("A", "ILIKE", Value::str("x")), "[('A', 'ilike', 'x')]"),
            (
                ops::binary(Op::Add, &a, &z).unwrap(),
                "[('a', '=', 1), ('z', '=', 1)]",
            ),
            (
                ops::binary(Op::Add, &z, &a).unwrap(),
                "[('z', '=', 1), ('a', '=', 1)]",
            ),
            (not(&of("a", "<>", one.clone())), "[('a', '=', 1)]"),
            (of("a", "=", Value::None), "[('a', '=', False)]"),
        ] {
            assert_eq!(show(&domain), expected);
        }
        // The two constants, by equality.
        let (yes, zero, two) = (Value::Bool(true), Value::Float(0.0), Value::Int(2));
        let of_values = |a: &Value, b: &Value| vec![a.clone(), Value::str("="), b.clone()];
        let made = run("odoo.Domain", of_values(&yes, &yes)).unwrap();
        assert_eq!(show(&made), "[(1, '=', 1)]");
        let made = parse(vec![Value::tuple(of_values(&zero, &one))]).unwrap();
        assert_eq!(show(&made), "[(0, '=', 1)]");
        for (a, b) in [(&two, &one), (&one, &two)] {
            assert!(run("odoo.Domain", of_values(a, b)).is_err());
        }
        // The keys of one dictionary equal the items of another, not as values.
        let view = |key: Value, part| {
            let mut dict = Dict::default();
            dict.insert(key, one.clone()).unwrap();
            Value::View(Rc::new(std::cell::RefCell::new(dict)), part)
        };
        let pair = Value::tuple(vec![Value::str("x"), one.clone()]);
        let (keys, items) = (view(pair, Part::Keys), view(Value::str("x"), Part::Items));
        assert!(keys.py_eq(&items));
        let (keys, items) = (of("a", "in", keys), of("a", "in", items));
        assert!(!keys.py_eq(&items) && items.py_eq(&items.clone()));
        // Everything is what an empty list was.
        assert!(!all.truthy() && none.truthy() && a.truthy());
        assert!(a.py_eq(&of("a", "=", one.clone())));
        let (list, tuple) = (
            Value::list(vec![one.clone()]),
            Value::tuple(vec![one.clone()]),
        );
        assert!(!of("a", "in", list).py_eq(&of("a", "in", tuple)));
        for (refused, kind) in [
            (
                vec![Value::str("a"), Value::str("is"), one.clone()],
                "ValueError",
            ),
            (
                vec![Value::str(""), Value::str("="), one.clone()],
                "TypeError",
            ),
            (
                vec![Value::list(vec![Value::str("&"), leaf("a", "=", one)])],
                "ValueError",
            ),
            (vec![Value::list(vec![Value::Int(5)])], "ValueError"),
            (vec![constant("NotImplemented")], "NotImplementedError"),
        ] {
            assert_eq!(&*run("odoo.Domain", refused).unwrap_err().kind, kind);
        }
        assert!(ops::binary(Op::BitAnd, &a, &z).is_err());
        // What has decided the result, nothing after it changes.
        let unknown = constant("NotImplemented");
        for (name, first, expected) in [
            ("odoo.Domain.OR", true, "[(1, '=', 1)]"),
            ("odoo.Domain.AND", false, "[(0, '=', 1)]"),
        ] {
            let of = |first| vec![Value::list(vec![Value::Bool(first), unknown.clone()])];
            assert_eq!(show(&run(name, of(first)).unwrap()), expected);
            assert!(run(name, of(!first)).is_err());
        }
        let ids = Value::list(vec![Value::Int(1)]);
        let some = of("id", "in", ids);
        let shown = crate::iter(&some).unwrap().collect().unwrap();
        let Value::Tuple(shown) = &shown[0] else {
            panic!("{shown:?}")
        };
        let Value::List(shown) = &shown[2] else {
            panic!("{shown:?}")
        };
        shown.borrow_mut().push(Value::Int(2));
        assert_eq!(show(&some), "[('id', 'in', [1])]");
        assert!(crate::value::Key::new(some).is_err());
        let not_a_number = of("a", "=", Value::Float(f64::NAN));
        assert!(not_a_number.py_eq(&not_a_number.clone()));
        // `any!` is for the ORM itself.
        let within = Value::list(vec![leaf("b", "any!", Value::list(Vec::new()))]);
        let outer = Value::list(vec![leaf("a", "any", within)]);
        let internal = |yes| {
            let args = Args::new().pos(outer.clone());
            builtins::call(&ctx, "odoo.Domain", args.kw("internal", Value::Bool(yes)))
        };
        let expected = "[('a', 'any', [('b', 'any!', [(1, '=', 1)])])]";
        assert_eq!(show(&internal(true).unwrap()), expected);
        assert!(internal(false).is_ok());
        assert!(parse(vec![leaf("b", "any!", Value::Bool(true))]).is_err());
        assert!(!show(&of("b", "any!", Value::Bool(true))).is_empty());
        assert_eq!(show(&constant("NotImplemented")), "NotImplemented");
    }
}
