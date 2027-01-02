//! Operators, subscripts and attributes.

use std::cmp::Ordering;
use std::rc::Rc;

use crate::call::{Args, Ctx, Func, call};
use crate::class;
use crate::codebook::Name;
use crate::context::Manager;
use crate::iter::Part;
use crate::value::{Dict, Exc, Key, R, Set, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    BitOr,
    BitAnd,
    BitXor,
}

impl Op {
    /// The special method of the left operand, that of the right one, and that
    /// of the left one for `op=`.
    fn methods(self) -> [&'static str; 3] {
        match self {
            Self::Add => ["__add__", "__radd__", "__iadd__"],
            Self::Sub => ["__sub__", "__rsub__", "__isub__"],
            Self::Mul => ["__mul__", "__rmul__", "__imul__"],
            Self::Div => ["__truediv__", "__rtruediv__", "__itruediv__"],
            Self::FloorDiv => ["__floordiv__", "__rfloordiv__", "__ifloordiv__"],
            Self::Mod => ["__mod__", "__rmod__", "__imod__"],
            Self::Pow => ["__pow__", "__rpow__", "__ipow__"],
            Self::BitOr => ["__or__", "__ror__", "__ior__"],
            Self::BitAnd => ["__and__", "__rand__", "__iand__"],
            Self::BitXor => ["__xor__", "__rxor__", "__ixor__"],
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::FloorDiv => "//",
            Self::Mod => "%",
            Self::Pow => "**",
            Self::BitOr => "|",
            Self::BitAnd => "&",
            Self::BitXor => "^",
        }
    }
}

enum Num {
    Int(i64),
    Float(f64),
}

fn num(value: &Value) -> Option<Num> {
    Some(match value {
        Value::Bool(b) => Num::Int(i64::from(*b)),
        Value::Int(i) => Num::Int(*i),
        Value::Float(f) => Num::Float(*f),
        Value::Instance(i) => match i.real {
            Some(real) => Num::Float(real),
            None => Num::Int(i.number?),
        },
        _ => return None,
    })
}

/// An integer as a float. Python rounds a large integer to nearest even, and
/// so does the cast.
#[expect(
    clippy::cast_precision_loss,
    reason = "Python's int to float conversion"
)]
pub(crate) fn float(i: i64) -> f64 {
    i as f64
}

/// Python has no such limit, so no `except` may take this for its own.
fn overflow() -> Exc {
    Exc::not_lowered("an integer beyond 64 bits")
}

fn zero_division(what: &str) -> Exc {
    Exc::new("ZeroDivisionError", what)
}

fn int_op(op: Op, a: i64, b: i64) -> R {
    let int = |v: Option<i64>| v.map(Value::Int).ok_or_else(overflow);
    match op {
        Op::Add => int(a.checked_add(b)),
        Op::Sub => int(a.checked_sub(b)),
        Op::Mul => int(a.checked_mul(b)),
        Op::Div if b == 0 => Err(zero_division("division by zero")),
        Op::Div => {
            // Beyond 2**53 an operand would round before the division, which
            // Python does not do.
            if a.unsigned_abs() > 1 << 53 || b.unsigned_abs() > 1 << 53 {
                return Err(overflow());
            }
            Ok(Value::Float(float(a) / float(b)))
        }
        Op::FloorDiv | Op::Mod if b == 0 => {
            Err(zero_division("integer division or modulo by zero"))
        }
        Op::FloorDiv => {
            let q = a.checked_div(b).ok_or_else(overflow)?;
            int(Some(if a % b != 0 && (a < 0) != (b < 0) {
                q - 1
            } else {
                q
            }))
        }
        Op::Mod => {
            let r = a.checked_rem(b).unwrap_or(0);
            int(Some(if r != 0 && (r < 0) != (b < 0) {
                r + b
            } else {
                r
            }))
        }
        Op::Pow => match u32::try_from(b) {
            Ok(b) => int(a.checked_pow(b)),
            Err(_) if b < 0 => float_op(op, float(a), float(b)),
            Err(_) => Err(overflow()),
        },
        Op::BitOr => Ok(Value::Int(a | b)),
        Op::BitAnd => Ok(Value::Int(a & b)),
        Op::BitXor => Ok(Value::Int(a ^ b)),
    }
}

fn float_op(op: Op, a: f64, b: f64) -> R {
    Ok(Value::Float(match op {
        Op::Add => a + b,
        Op::Sub => a - b,
        Op::Mul => a * b,
        Op::Div if b == 0.0 => return Err(zero_division("float division by zero")),
        Op::Div => a / b,
        Op::FloorDiv | Op::Mod if b == 0.0 => return Err(zero_division("float modulo")),
        Op::FloorDiv | Op::Mod => {
            // CPython's float_divmod.
            let mut rem = a % b;
            let mut div = (a - rem) / b;
            if rem == 0.0 {
                rem = 0.0_f64.copysign(b);
            } else if (b < 0.0) != (rem < 0.0) {
                rem += b;
                div -= 1.0;
            }
            if op == Op::Mod {
                rem
            } else if div == 0.0 {
                0.0_f64.copysign(a / b)
            } else {
                let floor = div.floor();
                if div - floor > 0.5 {
                    floor + 1.0
                } else {
                    floor
                }
            }
        }
        Op::Pow if a == 0.0 && b < 0.0 => {
            return Err(zero_division("0.0 cannot be raised to a negative power"));
        }
        Op::Pow if a < 0.0 && b.is_finite() && b.fract() != 0.0 => {
            return Err(Exc::not_lowered("a complex result of **"));
        }
        Op::Pow => {
            let r = a.powf(b);
            if r.is_infinite() && a.is_finite() && b.is_finite() {
                return Err(Exc::new("OverflowError", "Numerical result out of range"));
            }
            r
        }
        Op::BitOr | Op::BitAnd | Op::BitXor => {
            return Err(unsupported(op, &Value::Float(a), &Value::Float(b)));
        }
    }))
}

fn unsupported(op: Op, a: &Value, b: &Value) -> Exc {
    Exc::type_error(format!(
        "unsupported operand type(s) for {}: '{}' and '{}'",
        op.symbol(),
        a.type_name(),
        b.type_name()
    ))
}

/// `a op b` of two sets, which are the same object when `same`: CPython
/// copies the one then, where it would otherwise go through both.
fn set_op(op: Op, a: &Set, b: &Set, same: bool) -> Option<Set> {
    Some(match op {
        Op::BitOr | Op::BitAnd if same => a.copy(),
        Op::BitOr => a.union(b),
        Op::BitAnd => a.intersection(b),
        Op::Sub => a.difference(b),
        Op::BitXor => a.symmetric_difference(b),
        _ => return None,
    })
}

/// `a op= b` of two sets.
fn set_op_in_place(op: Op, a: &mut Set, b: &Set, same: bool) -> Option<()> {
    match op {
        Op::BitOr if same => {}
        Op::BitOr => a.update(b),
        Op::BitAnd if same => *a = a.copy(),
        Op::BitAnd => *a = a.intersection(b),
        Op::Sub | Op::BitXor if same => a.clear(),
        Op::Sub => a.difference_update(b),
        Op::BitXor => a.symmetric_difference_update(b),
        _ => return None,
    }
    Some(())
}

/// Whether two values are the same set.
fn same_set(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Set(a), Value::Set(b)) => Rc::ptr_eq(a, b),
        (Value::FrozenSet(a), Value::FrozenSet(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}

/// A set, or a view of keys or items as one.
fn as_set(value: &Value) -> R<Option<Set>> {
    match value {
        Value::Set(s) => Ok(Some(s.borrow().clone())),
        Value::FrozenSet(s) => Ok(Some((**s).clone())),
        Value::View(_, Part::Keys | Part::Items) => {
            Set::collect(crate::iter(value)?.collect()?).map(Some)
        }
        _ => Ok(None),
    }
}

/// `item in view`, for a view of keys or items.
fn in_view(view: &Value, item: &Value) -> R<bool> {
    match (view, item) {
        (Value::View(d, Part::Keys), key) => {
            let key = Key::new(key.clone())?;
            Ok(d.borrow().map.contains_key(&key))
        }
        (Value::View(d, Part::Items), Value::Tuple(pair)) => match &**pair {
            [key, value] => {
                let key = Key::new(key.clone())?;
                // To compare may run `__eq__`, which may change the dictionary.
                let own = d.borrow().map.get(&key).cloned();
                Ok(own.is_some_and(|own| own.py_eq(value)))
            }
            _ => Ok(false),
        },
        _ => Ok(false),
    }
}

/// `a op b` where one is a view of keys or items and the other is no set: Python goes
/// through that one as through any iterable.
fn view_op(op: Op, a: &Value, b: &Value) -> R<Option<Value>> {
    let is_view = |v: &Value| matches!(v, Value::View(_, Part::Keys | Part::Items));
    let is_plain = |v: &Value| matches!(v, Value::List(_) | Value::Tuple(_) | Value::Dict(_));
    let (view, other) = match (is_view(a), is_view(b)) {
        (true, _) if is_plain(b) => (a, b),
        (_, true) if is_plain(a) => (b, a),
        _ => return Ok(None),
    };
    let items = crate::iter(other)?.collect()?;
    let out = match op {
        Op::BitAnd => {
            // What is in the view is looked up in it: a value there need not be hashable.
            let mut both = Vec::new();
            for item in items {
                if in_view(view, &item)? {
                    both.push(item);
                }
            }
            Set::collect(both)?
        }
        Op::BitOr | Op::Sub => {
            let own = |v: &Value| Set::collect(crate::iter(v)?.collect()?);
            set_op(op, &own(a)?, &own(b)?, false).ok_or_else(|| unsupported(op, a, b))?
        }
        Op::BitXor => return Err(Exc::not_lowered("^ of a view and what is no set")),
        _ => return Ok(None),
    };
    Ok(Some(Value::Set(Rc::new(std::cell::RefCell::new(out)))))
}

fn is_counter(factory: &Value) -> bool {
    matches!(factory, Value::Builtin("collections.Counter"))
}

/// `a - b` of two counters: the counts that stay positive.
fn counter_sub(a: &Dict, b: &Dict) -> R<Option<Dict>> {
    if !(a.factory.as_ref().is_some_and(is_counter) && b.factory.as_ref().is_some_and(is_counter)) {
        return Ok(None);
    }
    let mut out = Dict {
        factory: a.factory.clone(),
        ..Dict::default()
    };
    let zero = Value::Int(0);
    for (key, count) in &a.map {
        let left = binary(Op::Sub, count, b.map.get(key).unwrap_or(&zero))?;
        if lt(&zero, &left)? {
            out.map.insert(key.clone(), left);
        }
    }
    for (key, count) in &b.map {
        if !a.map.contains_key(key) && lt(count, &zero)? {
            out.map.insert(key.clone(), neg(count)?);
        }
    }
    Ok(Some(out))
}

/// `items * n`. One that no memory could hold is refused as Python does it, for
/// texts and bytes with what `too_long` says.
fn repeat<T: Clone>(items: &[T], n: usize, too_long: Option<&str>) -> R<Vec<T>> {
    let most = isize::MAX.unsigned_abs() / size_of::<T>().max(1);
    let len = items.len().checked_mul(n).filter(|len| *len <= most);
    let len = len.ok_or_else(|| match too_long {
        Some(what) => Exc::new("OverflowError", what),
        None => Exc::new("MemoryError", ""),
    })?;
    let size = len * size_of::<T>();
    if size > crate::builtins::MOST_BYTES {
        // Python has them when there is room, and an error when there is none.
        let room = Vec::<u8>::new().try_reserve_exact(size);
        room.map_err(|_| Exc::new("MemoryError", ""))?;
        return Err(Exc::not_lowered(format!("{size} bytes at once")));
    }
    Ok(items.iter().cycle().take(len).cloned().collect())
}

fn repeat_text(text: &str, n: usize) -> R<String> {
    // Python counts characters, of which each may take several bytes here.
    let len = text.chars().count().checked_mul(n);
    if len.is_none_or(|len| isize::try_from(len).is_err()) {
        return Err(Exc::new("OverflowError", "repeated string is too long"));
    }
    let bytes = repeat(text.as_bytes(), n, None)?;
    String::from_utf8(bytes).map_err(|e| Exc::not_lowered(e.to_string()))
}

/// `a op b`.
#[expect(clippy::many_single_char_names, reason = "operand pairs")]
pub fn binary(op: Op, a: &Value, b: &Value) -> R {
    // A text formats an object, whatever the object says of `%`.
    if !matches!((op, a), (Op::Mod, Value::Str(_) | Value::Markup(_))) {
        let [name, reflected, _] = op.methods();
        if let Some(out) = class::operate(a, b, name, reflected)? {
            return Ok(out);
        }
    }
    if let Some((a, b)) = class::as_tuples(a, b)? {
        return binary(op, &a, &b);
    }
    match (num(a), num(b)) {
        (Some(Num::Int(x)), Some(Num::Int(y))) => {
            if let (Value::Bool(p), Value::Bool(q)) = (a, b) {
                match op {
                    Op::BitOr => return Ok(Value::Bool(p | q)),
                    Op::BitAnd => return Ok(Value::Bool(p & q)),
                    Op::BitXor => return Ok(Value::Bool(p ^ q)),
                    _ => {}
                }
            }
            return int_op(op, x, y);
        }
        (Some(x), Some(y)) => {
            let f = |n| match n {
                Num::Int(i) => float(i),
                Num::Float(f) => f,
            };
            return float_op(op, f(x), f(y));
        }
        _ => {}
    }
    if let Some(out) = crate::date::binary(op, a, b)? {
        return Ok(out);
    }
    if let Some(out) = crate::domain::binary(op, a, b)? {
        return Ok(out);
    }
    if let Some(out) = view_op(op, a, b)? {
        return Ok(out);
    }
    match (op, a, b) {
        (Op::Add, Value::Str(x), Value::Str(y)) => return Ok(Value::str(format!("{x}{y}"))),
        (Op::Add, Value::Bytes(x), Value::Bytes(y)) => {
            return Ok(Value::Bytes([&**x, &**y].concat().into()));
        }
        (Op::Add, Value::Markup(_), _) | (Op::Add, Value::Str(_), Value::Markup(_)) => {
            return crate::markup::joined(a, b);
        }
        (Op::Mod, Value::Markup(s), args) => return crate::markup::percent(s, args),
        (Op::Add, Value::List(x), Value::List(y)) => {
            let mut out = x.borrow().clone();
            out.extend(y.borrow().iter().cloned());
            return Ok(Value::list(out));
        }
        (Op::Add, Value::Tuple(x), Value::Tuple(y)) => {
            return Ok(Value::tuple(x.iter().chain(y.iter()).cloned().collect()));
        }
        (Op::Mul, n @ (Value::Int(_) | Value::Bool(_)), seq)
        | (Op::Mul, seq, n @ (Value::Int(_) | Value::Bool(_))) => {
            let n = match num(n) {
                Some(Num::Int(n)) => usize::try_from(n).unwrap_or(0),
                _ => 0,
            };
            match seq {
                Value::Str(s) => return Ok(Value::str(repeat_text(s, n)?)),
                Value::Markup(s) => return Ok(Value::Markup(repeat_text(s, n)?.into())),
                Value::Bytes(b) => {
                    let too_long = Some("repeated bytes are too long");
                    return Ok(Value::Bytes(repeat(b, n, too_long)?.into()));
                }
                Value::List(l) => return Ok(Value::list(repeat(&l.borrow(), n, None)?)),
                Value::Tuple(t) => return Ok(Value::tuple(repeat(t, n, None)?)),
                _ => {}
            }
        }
        (Op::Sub, Value::Dict(x), Value::Dict(y)) => {
            if let Some(out) = counter_sub(&x.borrow(), &y.borrow())? {
                return Ok(Value::dict(out));
            }
        }
        (Op::Mod, Value::Str(s), args) => return crate::format::percent(s, args),
        (
            Op::BitOr,
            Value::Dict(_) | Value::FrozenDict(_),
            Value::Dict(_) | Value::FrozenDict(_),
        ) => {
            let mut out = a.with_dict(Clone::clone);
            b.with_dict(|d| {
                for (k, v) in &d.map {
                    out.map.insert(k.clone(), v.clone());
                }
            });
            return Ok(match a {
                Value::FrozenDict(_) => Value::FrozenDict(Rc::new(out)),
                _ => Value::dict(out),
            });
        }
        (_, Value::Records(x), Value::Records(y)) => {
            if let Some(out) = crate::recordset::binary(op, x, y)? {
                return Ok(out);
            }
        }
        _ => {}
    }
    if let (Some(x), Some(y)) = (as_set(a)?, as_set(b)?)
        && let Some(out) = set_op(op, &x, &y, same_set(a, b))
    {
        return Ok(match a {
            Value::FrozenSet(_) => Value::FrozenSet(Rc::new(out)),
            _ => Value::set(out),
        });
    }
    Err(unsupported(op, a, b))
}

/// `a op= b`: lists, dictionaries and sets change in place.
pub fn inplace(op: Op, a: &Value, b: &Value) -> R {
    if let Some(out) = class::special(a, op.methods()[2], &[b])?
        && !matches!(out, Value::Builtin("NotImplemented"))
    {
        return Ok(out);
    }
    match (op, a) {
        (Op::Add, Value::List(l)) => {
            let items = crate::iter(b)?.collect()?;
            l.borrow_mut().extend(items);
            Ok(a.clone())
        }
        (Op::Mul, Value::List(l)) => {
            let Value::List(repeated) = binary(op, a, b)? else {
                return Err(unsupported(op, a, b));
            };
            let items = repeated.borrow().clone();
            *l.borrow_mut() = items;
            Ok(a.clone())
        }
        (Op::BitOr, Value::Dict(d)) => {
            let other = b.with_dict(Clone::clone);
            if !matches!(b, Value::Dict(_) | Value::FrozenDict(_)) {
                return Err(unsupported(op, a, b));
            }
            d.borrow_mut().map.extend(other.map);
            Ok(a.clone())
        }
        (_, Value::Set(s)) => {
            let other = as_set(b)?.ok_or_else(|| unsupported(op, a, b))?;
            // On a copy, which is put back when it is done: comparing two
            // items may read the set.
            let mut changed = s.borrow().clone();
            set_op_in_place(op, &mut changed, &other, same_set(a, b))
                .ok_or_else(|| unsupported(op, a, b))?;
            *s.borrow_mut() = changed;
            Ok(a.clone())
        }
        _ => binary(op, a, b),
    }
}

pub fn neg(value: &Value) -> R {
    if let Some(out) = class::special(value, "__neg__", &[])? {
        return Ok(out);
    }
    match num(value) {
        Some(Num::Int(i)) => i.checked_neg().map(Value::Int).ok_or_else(overflow),
        Some(Num::Float(f)) => Ok(Value::Float(-f)),
        None => crate::date::neg(value)?.ok_or_else(|| {
            Exc::type_error(format!(
                "bad operand type for unary -: '{}'",
                value.type_name()
            ))
        }),
    }
}

/// The exact order of an integer and a float. Rounding the integer keeps the
/// order unless the two tie; then the float is integral and the integers decide.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a float that ties with an i64 fits in an i128"
)]
fn int_float(x: i64, y: f64) -> Option<Ordering> {
    match float(x).partial_cmp(&y) {
        Some(Ordering::Equal) => Some(i128::from(x).cmp(&(y as i128))),
        order => order,
    }
}

/// How two sets compare, by whether each holds all of the other.
fn inclusion(sub: bool, sup: bool) -> Option<Ordering> {
    match (sub, sup) {
        (true, true) => Some(Ordering::Equal),
        (true, false) => Some(Ordering::Less),
        (false, true) => Some(Ordering::Greater),
        (false, false) => None,
    }
}

/// The order of two values, for `<` and its kin. `None` when neither is less
/// and they are not equal (a NaN).
pub fn compare(a: &Value, b: &Value) -> R<Option<Ordering>> {
    let order = order(a, b);
    if may_ask(a) || may_ask(b) {
        return crate::call::settled(order);
    }
    order
}

fn order(a: &Value, b: &Value) -> R<Option<Ordering>> {
    if let Some((x, y)) = class::as_tuples(a, b)? {
        // Its own comparison was asked first where the two are compared, and
        // not where they are items of two sequences.
        for name in ["__lt__", "__le__", "__gt__", "__ge__"] {
            if class::defines(a, name)? || class::defines(b, name)? {
                return Err(Exc::not_lowered(format!(
                    "comparing by {name} within a sequence"
                )));
            }
        }
        return order(&x, &y);
    }
    match (num(a), num(b)) {
        (Some(Num::Int(x)), Some(Num::Int(y))) => return Ok(Some(x.cmp(&y))),
        (Some(Num::Float(x)), Some(Num::Float(y))) => return Ok(x.partial_cmp(&y)),
        (Some(Num::Int(x)), Some(Num::Float(y))) => return Ok(int_float(x, y)),
        (Some(Num::Float(x)), Some(Num::Int(y))) => {
            return Ok(int_float(y, x).map(Ordering::reverse));
        }
        _ => {}
    }
    let sequence = |x: &[Value], y: &[Value]| {
        for (p, q) in x.iter().zip(y) {
            if !p.py_eq(q) {
                // In a sequence, a NaN is equal to itself but to no other, and
                // a value here does not know which one it is.
                if let (Value::Float(p), Value::Float(q)) = (p, q)
                    && p.is_nan()
                    && q.is_nan()
                {
                    return Err(Exc::not_lowered("comparing sequences that both have a NaN"));
                }
                return compare(p, q);
            }
        }
        Ok(Some(x.len().cmp(&y.len())))
    };
    match (a, b) {
        (Value::Str(x) | Value::Markup(x), Value::Str(y) | Value::Markup(y)) => Ok(Some(x.cmp(y))),
        (Value::Date(x), Value::Date(y)) => Ok(Some(x.cmp(y))),
        (Value::DateTime(x), Value::DateTime(y)) => Ok(Some(x.cmp(y))),
        (Value::Span(x), Value::Span(y)) => Ok(Some(x.cmp(y))),
        (Value::Tuple(x), Value::Tuple(y)) => sequence(x, y),
        (Value::List(x), Value::List(y)) => sequence(&x.borrow(), &y.borrow()),
        (Value::Set(_) | Value::FrozenSet(_), Value::Set(_) | Value::FrozenSet(_)) => {
            a.with_set(|x| {
                b.with_set(|y| {
                    // As in a sequence, both may hold the same NaN or not. What
                    // has a NaN in it is not equal to itself here.
                    let has_nan = |s: &Set| s.keys().any(|k| !k.0.py_eq(&k.0));
                    if has_nan(x) && has_nan(y) {
                        return Err(Exc::not_lowered("comparing sets that both have a NaN"));
                    }
                    Ok(inclusion(
                        x.keys().all(|k| y.has(k)),
                        y.keys().all(|k| x.has(k)),
                    ))
                })
            })
        }
        // Recordsets of a model compare as sets.
        (Value::Records(x), Value::Records(y)) if x.model == y.model => Ok(inclusion(
            x.ids.iter().all(|id| y.ids.contains(id)),
            y.ids.iter().all(|id| x.ids.contains(id)),
        )),
        _ => Err(Exc::type_error(format!(
            "'<' not supported between instances of '{}' and '{}'",
            a.type_name(),
            b.type_name()
        ))),
    }
}

pub fn lt(a: &Value, b: &Value) -> R<bool> {
    if let Some(out) = class::operate(a, b, "__lt__", "__gt__")? {
        return truth(&out);
    }
    Ok(compare(a, b)? == Some(Ordering::Less))
}

pub fn gt(a: &Value, b: &Value) -> R<bool> {
    match class::operate(a, b, "__gt__", "__lt__")? {
        Some(out) => truth(&out),
        None => lt(b, a),
    }
}

pub fn ge(a: &Value, b: &Value) -> R<bool> {
    match class::operate(a, b, "__ge__", "__le__")? {
        Some(out) => truth(&out),
        None => le(b, a),
    }
}

pub fn le(a: &Value, b: &Value) -> R<bool> {
    if let Some(out) = class::operate(a, b, "__le__", "__ge__")? {
        return truth(&out);
    }
    Ok(matches!(
        compare(a, b)?,
        Some(Ordering::Less | Ordering::Equal)
    ))
}

/// Whether comparing a value or asking it may run a special method.
fn may_ask(value: &Value) -> bool {
    matches!(
        value,
        Value::Instance(_)
            | Value::List(_)
            | Value::Tuple(_)
            | Value::Dict(_)
            | Value::FrozenDict(_)
            | Value::Set(_)
            | Value::FrozenSet(_)
            | Value::View(..)
    )
}

/// `bool(value)`.
pub fn truth(value: &Value) -> R<bool> {
    let is = value.truthy();
    if matches!(value, Value::Instance(_)) {
        return crate::call::settled(Ok(is));
    }
    Ok(is)
}

/// `a == b`.
pub fn eq(a: &Value, b: &Value) -> R<bool> {
    let equal = match (a, b) {
        (Value::Instance(_), _) | (_, Value::Instance(_)) => crate::class::equal(a, b, true),
        _ => a.py_eq(b),
    };
    if may_ask(a) || may_ask(b) {
        return crate::call::settled(Ok(equal));
    }
    Ok(equal)
}

/// `a is b`, for the operands the compiler lets through: singletons and
/// objects.
pub fn is(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::None, Value::None) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::List(x), Value::List(y)) => Rc::ptr_eq(x, y),
        (Value::Dict(x), Value::Dict(y)) => Rc::ptr_eq(x, y),
        (Value::Set(x), Value::Set(y)) => Rc::ptr_eq(x, y),
        (Value::Records(x), Value::Records(y)) => Rc::ptr_eq(x, y),
        (Value::Tuple(x), Value::Tuple(y)) => Rc::ptr_eq(x, y),
        (Value::Str(x), Value::Str(y)) => Rc::ptr_eq(x, y),
        (Value::FrozenDict(x), Value::FrozenDict(y)) => Rc::ptr_eq(x, y),
        (Value::FrozenSet(x), Value::FrozenSet(y)) => Rc::ptr_eq(x, y),
        (Value::Iter(x), Value::Iter(y)) => Rc::ptr_eq(x, y),
        (Value::Object(x), Value::Object(y)) => Rc::ptr_eq(x, y),
        (Value::Manager(x), Value::Manager(y)) => Rc::ptr_eq(x, y),
        (Value::ExitStack(x), Value::ExitStack(y)) => Rc::ptr_eq(x, y),
        (Value::Match(x), Value::Match(y)) => Rc::ptr_eq(x, y),
        (Value::Logger, Value::Logger) => true,
        (Value::StackMap(x), Value::StackMap(y)) => Rc::ptr_eq(x, y),
        (Value::Func(x), Value::Func(y)) => Rc::ptr_eq(&x.f, &y.f),
        (Value::Sql(x), Value::Sql(y)) => Rc::ptr_eq(x, y),
        // There is one domain for everything and one for nothing.
        (Value::Domain(x), Value::Domain(y)) => {
            Rc::ptr_eq(x, y)
                || matches!((&**x, &**y), (crate::Domain::Bool(x), crate::Domain::Bool(y)) if x == y)
        }
        (Value::Env(_), Value::Env(_)) => a.py_eq(b),
        (Value::Class(x), Value::Class(y)) => x.name == y.name,
        (Value::Instance(x), Value::Instance(y)) => Rc::ptr_eq(x, y),
        (Value::Error(x), Value::Error(y)) => Rc::ptr_eq(x, y),
        (Value::ErrorClass(x), Value::ErrorClass(y)) => x.first() == y.first(),
        (Value::Builtin(x), Value::Builtin(y)) => x == y,
        (Value::DateTime(x), Value::DateTime(y)) => Rc::ptr_eq(x, y),
        (Value::Bytes(x), Value::Bytes(y)) | (Value::Digest(x), Value::Digest(y)) => {
            Rc::ptr_eq(x, y)
        }
        _ => false,
    }
}

/// `item in container`.
pub fn contains(ctx: &Ctx, container: &Value, item: &Value) -> R<bool> {
    let has = has_item(ctx, container, item);
    crate::call::settled(has)
}

fn has_item(ctx: &Ctx, container: &Value, item: &Value) -> R<bool> {
    let hashed = || Key::new(item.clone());
    match container {
        Value::Dict(d) | Value::View(d, Part::Keys) => Ok(d.borrow().map.contains_key(&hashed()?)),
        Value::FrozenDict(d) => Ok(d.map.contains_key(&hashed()?)),
        Value::Set(_) | Value::FrozenSet(_) => {
            let key = hashed()?;
            Ok(container.with_set(|s| s.has(&key)))
        }
        Value::Str(s) | Value::Markup(s) => match item {
            Value::Str(part) | Value::Markup(part) => Ok(s.contains(&**part)),
            _ => Err(Exc::type_error(
                "'in <string>' requires string as left operand",
            )),
        },
        Value::Records(r) => crate::recordset::contains(ctx, r, item),
        Value::Instance(_)
            if let Some(has) = class::special(container, "__contains__", &[item])? =>
        {
            truth(&has)
        }
        // `model in env`: the models that the host has.
        Value::Env(_) => match item {
            Value::Str(model) => ctx.host.has_model(model),
            _ => Ok(false),
        },
        Value::Fields(model, _) => match item {
            Value::Str(name) => Ok(&**name == "id" || ctx.host.field_type(model, name).is_some()),
            _ => Ok(false),
        },
        other => {
            let mut items = crate::iter(other)?;
            while let Some(v) = items.next()? {
                if v.py_eq(item) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

/// The place in what has that many items, which `of` says in the error.
fn index(of: &str, len: usize, at: &Value) -> R<usize> {
    let Some(Num::Int(i)) = num(at) else {
        return Err(Exc::type_error("indices must be integers or slices"));
    };
    let i = if i < 0 {
        i64::try_from(len).map_err(|_| overflow())? + i
    } else {
        i
    };
    usize::try_from(i)
        .ok()
        .filter(|i| *i < len)
        .ok_or_else(|| Exc::new("IndexError", format!("{of} index out of range")))
}

fn key_error(key: &Value) -> Exc {
    Exc::new("KeyError", crate::format::repr(key))
}

/// `value[key]`.
pub fn getitem(ctx: &Ctx, value: &Value, key: &Value) -> R {
    if let Some(item) = class::special(value, "__getitem__", &[key])? {
        return Ok(item);
    }
    match value {
        Value::Dict(d) => {
            let hashed = Key::new(key.clone())?;
            let (found, factory) = {
                let d = d.borrow();
                (d.map.get(&hashed).cloned(), d.factory.clone())
            };
            match (found, factory) {
                (Some(v), _) => Ok(v),
                (None, Some(factory)) if is_counter(&factory) => Ok(Value::Int(0)),
                (None, Some(factory)) => {
                    let made = call(ctx, &factory, Args::new())?;
                    d.borrow_mut().map.insert(hashed, made.clone());
                    Ok(made)
                }
                (None, None) => Err(key_error(key)),
            }
        }
        Value::Match(found) => found.group(key),
        // An option of the server, which the host has.
        Value::Builtin("odoo.tools.config") => match key {
            Value::Str(option) => ctx.host.option(option),
            _ => Err(key_error(key)),
        },
        Value::StackMap(maps) => {
            for map in maps.borrow().iter().rev() {
                if contains(ctx, map, key)? {
                    return getitem(ctx, map, key);
                }
            }
            Err(key_error(key))
        }
        Value::FrozenDict(d) => d
            .map
            .get(&Key::new(key.clone())?)
            .cloned()
            .ok_or_else(|| key_error(key)),
        Value::List(l) => {
            let l = l.borrow();
            Ok(l[index("list", l.len(), key)?].clone())
        }
        Value::Tuple(t) => Ok(t[index("tuple", t.len(), key)?].clone()),
        Value::Str(s) => {
            let chars: Vec<char> = s.chars().collect();
            Ok(Value::str(
                chars[index("string", chars.len(), key)?].to_string(),
            ))
        }
        Value::Markup(s) => getitem(ctx, &Value::Str(Rc::clone(s)), key).map(of_markup),
        Value::Records(r) => match key {
            Value::Str(field) => crate::recordset::field(ctx, r, field),
            _ => Ok(crate::recordset::with_ids(
                r,
                // Its ids are a tuple.
                vec![r.ids[index("tuple", r.ids.len(), key)?]],
            )),
        },
        Value::Fields(model, _) => match key {
            Value::Str(name) if contains(ctx, value, key)? => {
                Ok(Value::Field(Rc::new((Rc::clone(model), Rc::clone(name)))))
            }
            _ => Err(key_error(key)),
        },
        Value::Env(env) => match key {
            Value::Str(model) => Ok(Value::records(model, Vec::new(), Rc::clone(env))),
            _ => Err(key_error(key)),
        },
        other => Err(Exc::type_error(format!(
            "'{}' object is not subscriptable",
            other.type_name()
        ))),
    }
}

/// A piece of a `Markup`, which is one too.
fn of_markup(piece: Value) -> Value {
    match piece {
        Value::Str(piece) => Value::Markup(piece),
        other => other,
    }
}

/// The tuple that is cut for an object of a `NamedTuple`.
fn sliced(value: &Value) -> R<Option<Value>> {
    let tuple = class::as_tuple(value)?;
    if tuple.is_some() && class::defines(value, "__getitem__")? {
        return Err(Exc::not_lowered("a slice for a __getitem__"));
    }
    Ok(tuple)
}

/// `value[lower:upper]`.
pub fn slice(value: &Value, lower: &Value, upper: &Value) -> R {
    if let Some(tuple) = sliced(value)? {
        return slice(&tuple, lower, upper);
    }
    let bounds = |len: usize| -> R<(usize, usize)> {
        let clamp = |v: &Value, default: usize| match v {
            Value::None => Ok(default),
            v => match num(v) {
                Some(Num::Int(i)) if i < 0 => {
                    let back = usize::try_from(i.unsigned_abs()).unwrap_or(usize::MAX);
                    Ok(len.saturating_sub(back))
                }
                Some(Num::Int(i)) => Ok(usize::try_from(i).unwrap_or(usize::MAX).min(len)),
                _ => Err(Exc::type_error("slice indices must be integers or None")),
            },
        };
        let from = clamp(lower, 0)?;
        Ok((from, clamp(upper, len)?.max(from)))
    };
    match value {
        Value::List(l) => {
            let l = l.borrow();
            let (a, b) = bounds(l.len())?;
            Ok(Value::list(l[a..b].to_vec()))
        }
        Value::Bytes(bytes) => {
            let (a, b) = bounds(bytes.len())?;
            Ok(Value::Bytes(bytes[a..b].into()))
        }
        Value::Tuple(t) => {
            let (a, b) = bounds(t.len())?;
            Ok(Value::tuple(t[a..b].to_vec()))
        }
        Value::Str(s) => {
            let chars: Vec<char> = s.chars().collect();
            let (a, b) = bounds(chars.len())?;
            Ok(Value::str(chars[a..b].iter().collect::<String>()))
        }
        Value::Markup(s) => slice(&Value::Str(Rc::clone(s)), lower, upper).map(of_markup),
        Value::Records(r) => {
            let (a, b) = bounds(r.ids.len())?;
            Ok(crate::recordset::with_ids(r, r.ids[a..b].to_vec()))
        }
        other => Err(Exc::type_error(format!(
            "'{}' object is not subscriptable",
            other.type_name()
        ))),
    }
}

/// `value[lower:upper:step]`.
pub fn slice_step(value: &Value, lower: &Value, upper: &Value, step: &Value) -> R {
    if let Some(tuple) = sliced(value)? {
        return slice_step(&tuple, lower, upper, step);
    }
    if let Value::Markup(s) = value {
        return slice_step(&Value::Str(Rc::clone(s)), lower, upper, step).map(of_markup);
    }
    let int = |v: &Value| match v {
        Value::None => Ok(None),
        v => match num(v) {
            Some(Num::Int(i)) => Ok(Some(i)),
            _ => Err(Exc::type_error("slice indices must be integers or None")),
        },
    };
    // What cannot be sliced is refused before the bounds are looked at.
    if !matches!(
        value,
        Value::List(_) | Value::Tuple(_) | Value::Str(_) | Value::Bytes(_) | Value::Records(_)
    ) {
        return Err(Exc::type_error(format!(
            "'{}' object is not subscriptable",
            value.type_name()
        )));
    }
    let step = int(step)?.unwrap_or(1);
    if step == 1 {
        return slice(value, lower, upper);
    }
    if step == 0 {
        return Err(Exc::new("ValueError", "slice step cannot be zero"));
    }
    let (lower, upper) = (int(lower)?, int(upper)?);
    // CPython's `PySlice_AdjustIndices`.
    let picked = |len: usize| -> Vec<usize> {
        let len = i64::try_from(len).unwrap_or(i64::MAX);
        let (first, last) = if step < 0 { (-1, len - 1) } else { (0, len) };
        let clamp = |bound: Option<i64>, default: i64| match bound {
            None => default,
            Some(i) if i < 0 => i.saturating_add(len).max(first),
            Some(i) => i.min(last),
        };
        let mut at = clamp(lower, if step < 0 { last } else { first });
        let end = clamp(upper, if step < 0 { first } else { last });
        let mut out = Vec::new();
        while (step > 0 && at < end) || (step < 0 && at > end) {
            out.push(usize::try_from(at).unwrap_or(0));
            match at.checked_add(step) {
                Some(next) => at = next,
                None => break,
            }
        }
        out
    };
    match value {
        Value::List(l) => {
            let l = l.borrow();
            Ok(Value::list(
                picked(l.len()).into_iter().map(|i| l[i].clone()).collect(),
            ))
        }
        Value::Bytes(b) => {
            let bytes: Vec<u8> = picked(b.len()).into_iter().map(|i| b[i]).collect();
            Ok(Value::Bytes(bytes.into()))
        }
        Value::Tuple(t) => Ok(Value::tuple(
            picked(t.len()).into_iter().map(|i| t[i].clone()).collect(),
        )),
        Value::Str(s) => {
            let chars: Vec<char> = s.chars().collect();
            Ok(Value::str(
                picked(chars.len())
                    .into_iter()
                    .map(|i| chars[i])
                    .collect::<String>(),
            ))
        }
        Value::Records(r) => Ok(crate::recordset::with_ids(
            r,
            picked(r.ids.len()).into_iter().map(|i| r.ids[i]).collect(),
        )),
        _ => unreachable!("refused above"),
    }
}

/// `target[key] = value`.
pub fn setitem(ctx: &Ctx, target: &Value, key: Value, value: Value) -> R<()> {
    if class::special(target, "__setitem__", &[&key, &value])?.is_some() {
        return Ok(());
    }
    match target {
        Value::Dict(d) => {
            let key = Key::new(key)?;
            d.borrow_mut().map.insert(key, value);
            Ok(())
        }
        Value::List(l) => {
            let at = index("list assignment", l.borrow().len(), &key)?;
            l.borrow_mut()[at] = value;
            Ok(())
        }
        Value::Records(r) => match &key {
            Value::Str(field) => setattr(ctx, &Value::Records(Rc::clone(r)), field, value),
            _ => Err(Exc::type_error("recordsets are assigned by field name")),
        },
        other => Err(Exc::type_error(format!(
            "'{}' object does not support item assignment",
            other.type_name()
        ))),
    }
}

/// `del target[key]`.
pub fn delitem(target: &Value, key: &Value) -> R<()> {
    if class::special(target, "__delitem__", &[key])?.is_some() {
        return Ok(());
    }
    match target {
        Value::Dict(d) => {
            let hashed = Key::new(key.clone())?;
            d.borrow_mut()
                .map
                .shift_remove(&hashed)
                .map(|_| ())
                .ok_or_else(|| key_error(key))
        }
        Value::List(l) => {
            let at = index("list assignment", l.borrow().len(), key)?;
            l.borrow_mut().remove(at);
            Ok(())
        }
        other => Err(Exc::type_error(format!(
            "'{}' object doesn't support item deletion",
            other.type_name()
        ))),
    }
}

/// `value.name`.
pub fn attr(ctx: &Ctx, value: &Value, name: impl Into<Name>) -> R {
    attr_at(ctx, value, name.into())
}

fn attr_at(ctx: &Ctx, value: &Value, at: Name) -> R {
    let name = at.text();
    if name == "__class__" {
        return class_of(value);
    }
    match value {
        Value::Class(_) | Value::Instance(_) => {
            class::attr(ctx, value, name)?.ok_or_else(|| no_attribute(value, name))
        }
        Value::Builtin(of) if name == "__name__" => {
            Ok(Value::str(of.rsplit('.').next().unwrap_or(of)))
        }
        Value::Func(f) if name == "__name__" => {
            Ok(Value::str(f.name.rsplit('.').next().unwrap_or(&f.name)))
        }
        Value::Func(f) => f.given(name).ok_or_else(|| no_attribute(value, name)),
        Value::Records(r) => crate::recordset::attr(ctx, r, at),
        Value::Error(e) if e.given.borrow().iter().any(|(known, _)| **known == *name) => {
            let given = e.given.borrow();
            let found = given.iter().find(|(known, _)| **known == *name);
            Ok(found.map_or(Value::None, |(_, value)| value.clone()))
        }
        Value::Field(field) => match class::field_member(ctx, value, field, name)? {
            Some(value) => Ok(value),
            None => ctx.host.field_attr(&field.0, &field.1, name),
        },
        Value::Env(env) => match name {
            "context" => Ok(Value::FrozenDict(Rc::clone(&env.context))),
            "su" => Ok(Value::Bool(env.su)),
            "_" => Ok(Value::Builtin("odoo.translate")),
            "company" | "companies" => {
                check_companies(ctx, env)?;
                ctx.host.env_attr(env, name)
            }
            _ => ctx.host.env_attr(env, name),
        },
        // Midnight, which is the only time of a day that there is here.
        Value::Builtin("datetime.time.min")
            if matches!(name, "hour" | "minute" | "second" | "microsecond") =>
        {
            Ok(Value::Int(0))
        }
        Value::Date(_) | Value::DateTime(_) | Value::Span(_) | Value::Delta(_)
            if let Some(part) = crate::date::attr(value, name) =>
        {
            Ok(part)
        }
        Value::Sql(sql) if name != "join" => sql.attr(name),
        // What the host knows of the class, as `_order`.
        Value::Model(model) if let Some(known) = ctx.host.model_attr(model, name) => Ok(known),
        other
            if crate::methods::NAMES.contains(&name)
                && crate::methods::has_special(other, name) =>
        {
            let bound = other.clone();
            Ok(crate::call::bound(name, move |ctx, args| {
                crate::methods::call(ctx, &bound, name, args)
            }))
        }
        other => Err(no_attribute(other, name)),
    }
}

/// `type(value)`.
pub(crate) fn class_of(value: &Value) -> R {
    Ok(match value {
        Value::Instance(i) => Value::Class(i.class),
        // Which of them it is, the error alone does not say as a class.
        Value::Error(_) => return Err(Exc::not_lowered("the class of an error")),
        Value::View(_, part) => Value::Builtin(match part {
            Part::Keys => "dict_keys",
            Part::Values => "dict_values",
            Part::Items => "dict_items",
        }),
        // By the name that a module has it under.
        Value::Markup(_) => Value::Builtin("markupsafe.Markup"),
        Value::ExitStack(_) => Value::Builtin("contextlib.ExitStack"),
        Value::Manager(m) if matches!(**m, Manager::Null(_)) => {
            Value::Builtin("contextlib.nullcontext")
        }
        Value::Manager(m) if matches!(**m, Manager::Suppress(_)) => {
            Value::Builtin("contextlib.suppress")
        }
        value => Value::Builtin(value.type_name()),
    })
}

pub(crate) fn no_attribute(value: &Value, name: &str) -> Exc {
    Exc::new(
        "AttributeError",
        format!("'{}' object has no attribute '{name}'", value.type_name()),
    )
}

/// `target.name = value`.
pub fn setattr(ctx: &Ctx, target: &Value, name: &str, value: Value) -> R<()> {
    let r = match target {
        Value::Records(r) => r,
        Value::Class(_) | Value::Instance(_) => return class::setattr(ctx, target, name, value),
        // So does a function; what it has of its own is not set here.
        Value::Func(f) if name.starts_with("__") => {
            return Err(Exc::not_lowered(format!(
                "{name} of the function {}",
                f.name
            )));
        }
        Value::Func(Func {
            given: Some(given), ..
        }) => {
            let mut given = given.borrow_mut();
            given.retain(|(known, _)| **known != *name);
            given.push((name.into(), value));
            return Ok(());
        }
        // An exception keeps what it is given.
        Value::Error(e) => {
            let mut given = e.given.borrow_mut();
            given.retain(|(known, _)| **known != *name);
            given.push((name.into(), value));
            return Ok(());
        }
        _ => return Err(no_attribute(target, name)),
    };
    if r.ids.is_empty() {
        return Ok(());
    }
    ctx.host.set_field(ctx, r, name, value)
}

/// `value.name(...)`.
pub fn call_method(ctx: &Ctx, value: &Value, name: impl Into<Name>, args: Args) -> R {
    call_at(ctx, value, name.into(), args)
}

fn call_at(ctx: &Ctx, value: &Value, at: Name, args: Args) -> R {
    let name = at.text();
    match value {
        Value::Records(r) => crate::recordset::call(ctx, r, at, args),
        // Of a model that there is, its empty record.
        Value::Env(_) if name == "get" => {
            let mut p = crate::Params::new("get", args);
            let (key, default) = (p.required("key")?, p.optional("default")?);
            p.finish()?;
            if contains(ctx, value, &key)? {
                return getitem(ctx, value, &key);
            }
            Ok(default.unwrap_or(Value::None))
        }
        Value::Env(_) => call(ctx, &attr(ctx, value, name)?, args),
        Value::Field(_) => class::call_field(ctx, value, name, args),
        Value::Class(_) | Value::Instance(_) => class::call_method(ctx, value, name, args),
        other => crate::call::settled(crate::methods::call(ctx, other, name, args)),
    }
}

/// `~value`.
pub fn invert(value: &Value) -> R {
    if let Some(out) = class::special(value, "__invert__", &[])? {
        return Ok(out);
    }
    match value {
        Value::Int(i) => Ok(Value::Int(!i)),
        Value::Bool(b) => Ok(Value::Int(!i64::from(*b))),
        Value::Domain(d) => Ok(Value::Domain(Rc::clone(d).negated())),
        other => Err(Exc::type_error(format!(
            "bad operand type for unary ~: '{}'",
            other.type_name()
        ))),
    }
}

/// The value of a property, or of an attribute of the class, that a call by its
/// name reads first. `None` for a method.
pub fn property(ctx: &Ctx, value: &Value, name: impl Into<Name>) -> R<Option<Value>> {
    let name = name.into();
    match value {
        Value::Records(r) if ctx.codebook.method(r, name).is_none() => ctx
            .codebook
            .getter(r, name)
            .map(|_| attr(ctx, value, name))
            .transpose(),
        _ => Ok(None),
    }
}

/// The value of an attribute of a class. Read from a record, which is then the
/// argument, a function is bound to it.
pub fn class_value(value: Value, args: Args) -> R {
    Ok(match (value, args.pos.into_iter().next()) {
        (Value::Func(f), Some(this)) if f.is_bound() => {
            let name = Rc::clone(&f.name);
            crate::call::bound(&name, move |ctx, mut args: Args| {
                args.pos.insert(0, this.clone());
                (f.f)(ctx, args)
            })
        }
        (value, _) => value,
    })
}

/// `super().name(...)` in a method of a record, where the host has the next
/// definition.
pub fn call_super(ctx: &Ctx, value: &Value, name: &'static str, args: Args) -> R {
    match value {
        // Below a method of the program that has the name of one that records
        // have by themselves is that one.
        Value::Records(r) if crate::recordset::NAMES.contains(&name) => {
            crate::recordset::native(ctx, r, name, args)
        }
        Value::Records(r) => ctx.host.call_super(ctx, r, name, args),
        other => Err(no_attribute(other, name)),
    }
}

/// The items a tuple target takes: exactly `n`.
pub fn unpack(value: &Value, n: usize) -> R<std::vec::IntoIter<Value>> {
    let items = crate::iter(value)?.collect()?;
    if items.len() == n {
        Ok(items.into_iter())
    } else {
        Err(Exc::new(
            "ValueError",
            format!("expected {n} values to unpack, got {}", items.len()),
        ))
    }
}

/// The items a tuple target with a starred part takes: `before` of them, the
/// list of what is in between, and `after` of them.
pub fn unpack_starred(value: &Value, before: usize, after: usize) -> R<std::vec::IntoIter<Value>> {
    let mut items = crate::iter(value)?.collect()?;
    if items.len() < before + after {
        return Err(Exc::new(
            "ValueError",
            format!(
                "not enough values to unpack (expected at least {}, got {})",
                before + after,
                items.len()
            ),
        ));
    }
    let tail = items.split_off(items.len() - after);
    let middle = items.split_off(before);
    items.push(Value::list(middle));
    items.extend(tail);
    Ok(items.into_iter())
}

/// The items a sequence pattern takes, `None` when the value does not fit it:
/// `before` of them, or with a starred part also the list of what is in between
/// and `after` of them. Only a list and a tuple are sequences to a pattern: a
/// text is none, and neither is what is only gone through once.
pub fn sequence(
    value: &Value,
    before: usize,
    after: Option<usize>,
) -> R<Option<std::vec::IntoIter<Value>>> {
    let len = match value {
        Value::List(items) => items.borrow().len(),
        Value::Tuple(items) => items.len(),
        // Its class may be one.
        Value::Instance(_) => {
            return Err(Exc::not_lowered(format!(
                "a sequence pattern for a {}",
                value.type_name()
            )));
        }
        _ => return Ok(None),
    };
    match after {
        None if len == before => unpack(value, before).map(Some),
        Some(after) if len >= before + after => unpack_starred(value, before, after).map(Some),
        _ => Ok(None),
    }
}

/// `{**value}` into `dict`.
pub fn update(dict: &mut Dict, value: &Value) -> R<()> {
    if !matches!(value, Value::Dict(_) | Value::FrozenDict(_)) {
        return Err(Exc::type_error(format!(
            "'{}' object is not a mapping",
            value.type_name()
        )));
    }
    value.with_dict(|d| {
        for (k, v) in &d.map {
            dict.map.insert(k.clone(), v.clone());
        }
    });
    Ok(())
}

/// The check that Odoo's `Environment.company` and `Environment.companies` make
/// before they answer: the companies that the context allows are all companies
/// of the user. A superuser is not checked, and neither is a context that names
/// no company.
fn check_companies(ctx: &Ctx, env: &Rc<crate::Env>) -> R<()> {
    let allowed = env.context.get(&Value::str("allowed_company_ids"));
    let Some(allowed) = allowed.filter(|ids| !env.su && ids.truthy()) else {
        return Ok(());
    };
    // Odoo's `env.user` is the user as a superuser, who may read its companies.
    let user = ctx.host.env_attr(env, "user")?;
    let user = call_method(ctx, &user, "sudo", Args::new())?;
    let of_user = call_method(ctx, &user, "_get_company_ids", Args::new())?;
    let set = |ids: Value| crate::builtins::call(ctx, "set", Args::new().pos(ids));
    let others = binary(Op::Sub, &set(allowed.clone())?, &set(of_user)?)?;
    if !others.truthy() {
        return Ok(());
    }
    let text = Value::str("Access to unauthorized or invalid companies.");
    let of = Value::Env(Rc::clone(env));
    let text = crate::translate::by(ctx, "odoo.orm.environments", &of, Args::new().pos(text))?;
    Err(Exc::new(
        "odoo.exceptions.AccessError",
        crate::format::text(&text)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn less(a: &[&Value], b: &[&Value]) -> R<bool> {
        let set = |items: &[&Value]| Set::collect(items.iter().map(|&v| v.clone()));
        lt(
            &Value::FrozenSet(Rc::new(set(a)?)),
            &Value::FrozenSet(Rc::new(set(b)?)),
        )
    }

    /// Only a superuser reads the company of a context that allows a company
    /// which is not one of the user's.
    #[test]
    fn companies_of_the_context_are_those_of_the_user() {
        const METHODS: &[crate::Method] = &[crate::Method {
            model: "res.users",
            name: "_get_company_ids",
            f: |_, _| Ok(Value::tuple(vec![Value::Int(1), Value::Int(2)])),
        }];
        let mut host = crate::MemoryHost::default();
        let user = Value::records("res.users", vec![7], Rc::default());
        host.env.insert("user".into(), user);
        host.env.insert("company".into(), Value::Int(1));
        host.env.insert("companies".into(), Value::Int(2));
        let ctx = Ctx::new(Rc::new(host), METHODS, 12);
        let read = |su, allowed: &[i64], name| {
            let mut context = Dict::default();
            if !allowed.is_empty() {
                let ids = allowed.iter().map(|id| Value::Int(*id)).collect();
                let key = Value::str("allowed_company_ids");
                context.insert(key, Value::list(ids)).unwrap();
            }
            let env = crate::Env {
                su,
                context: Rc::new(context),
                ..crate::Env::default()
            };
            attr(&ctx, &Value::Env(Rc::new(env)), name)
        };
        // An option of the server is the host's to say.
        let config = Value::Builtin("odoo.tools.config");
        let option = getitem(&ctx, &config, &Value::str("test_enable"));
        assert_eq!(&*option.err().unwrap().kind, crate::value::NOT_LOWERED);
        // What is no name is no model, and whether a name is one is the
        // host's to say.
        let env = Value::Env(Rc::default());
        let asked = contains(&ctx, &env, &Value::str("res.users"));
        assert_eq!(&*asked.err().unwrap().kind, crate::value::NOT_LOWERED);
        assert!(!contains(&ctx, &env, &Value::Int(1)).unwrap());
        assert!(
            read(false, &[2, 1], "company")
                .unwrap()
                .py_eq(&Value::Int(1))
        );
        assert!(read(false, &[], "companies").unwrap().py_eq(&Value::Int(2)));
        assert!(read(true, &[3], "company").unwrap().py_eq(&Value::Int(1)));
        for name in ["company", "companies"] {
            let error = read(false, &[1, 3], name).err().unwrap();
            assert_eq!(&*error.kind, "odoo.exceptions.AccessError");
            assert_eq!(
                error.message,
                "Access to unauthorized or invalid companies."
            );
        }
    }

    /// An exception keeps what a program gives it by name, also once it is
    /// raised, and it says the same with or without.
    #[test]
    fn an_exception_keeps_what_it_is_given() {
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), &[], 12);
        let plain = Exc::new("odoo.exceptions.AccessError", "no");
        let error = Value::Error(Rc::new(Exc::new("odoo.exceptions.AccessError", "no")));
        assert!(attr(&ctx, &error, "context").is_err());
        setattr(&ctx, &error, "context", Value::Int(1)).unwrap();
        setattr(&ctx, &error, "context", Value::Int(2)).unwrap();
        assert!(attr(&ctx, &error, "context").unwrap().py_eq(&Value::Int(2)));
        let raised = crate::call::raise(&ctx, &error);
        assert_eq!(raised, plain);
        assert!(plain.given.borrow().is_empty());
        let given = raised.given.borrow();
        assert!(matches!(&given[..], [(name, Value::Int(2))] if &**name == "context"));
    }

    /// A call by name reads a property first, and neither a method nor what
    /// only another model has.
    #[test]
    fn a_property_is_read_and_a_method_is_not() {
        const fn method(model: &'static str, name: &'static str) -> crate::Method {
            crate::Method {
                model,
                name,
                f: |_, _| Ok(Value::Int(7)),
            }
        }
        const METHODS: &[crate::Method] = &[
            method("m", "both"),
            method("m", "both@get"),
            method("m", "value@get"),
        ];
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), METHODS, 12);
        let of = |model: &str| Value::records(model, vec![1], Rc::new(crate::Env::default()));
        let read = |model: &str, name| property(&ctx, &of(model), name).unwrap().is_some();
        assert!(read("m", "value"));
        assert!(!read("m", "both"));
        assert!(!read("n", "value"));
        assert!(
            property(&ctx, &Value::str("text"), "value")
                .unwrap()
                .is_none()
        );
        // By a name that only the run knows, a method comes with its record.
        let named = Args::new().pos(of("m")).pos(Value::str("both"));
        let bound = crate::builtins::call(&ctx, "getattr", named).unwrap();
        assert!(
            call(&ctx, &bound, Args::new())
                .unwrap()
                .py_eq(&Value::Int(7))
        );
        // A function that is an attribute of the class gets the record too.
        let count = || crate::func("value", |_, args| Ok(Value::tuple(args.pos)));
        for (args, given) in [(Args::new(), 1), (Args::new().pos(of("m")), 2)] {
            let read = class_value(count(), args).unwrap();
            let made = call(&ctx, &read, Args::new().pos(Value::None)).unwrap();
            assert!(
                matches!(&made, Value::Tuple(t) if t.len() == given),
                "{made:?}"
            );
        }
    }

    /// Whether two sets share a NaN is a matter of which object it is, so only
    /// one with a NaN on one side has an order.
    #[test]
    fn sets_with_a_nan() {
        let (nan, one) = (Value::Float(f64::NAN), Value::Int(1));
        let nested = Value::tuple(vec![nan.clone()]);
        for with in [&nan, &nested] {
            assert!(less(&[with], &[with, &one]).is_err());
            assert!(matches!(less(&[&one], &[with, &one]), Ok(true)));
            assert!(matches!(less(&[with, &one], &[&one]), Ok(false)));
        }
    }
}
