//! Methods of strings, lists, tuples, dictionaries, sets and dates.

use std::fmt::Write as _;
use std::rc::Rc;

use crate::call::{Args, Ctx, Params};
use crate::class;
use crate::iter::{Part, iter};
use crate::ops;
use crate::value::{Exc, Key, R, Set, Value};

/// Every method name [`call`] answers for some type.
pub const NAMES: &[&str] = &[
    "__contains__",
    "__getitem__",
    "add",
    "append",
    "clear",
    "copy",
    "count",
    "critical",
    "date",
    "debug",
    "decode",
    "difference",
    "discard",
    "encode",
    "end",
    "endswith",
    "enter_context",
    "error",
    "exception",
    "extend",
    "find",
    "findall",
    "finditer",
    "format",
    "fullmatch",
    "get",
    "group",
    "groupdict",
    "groups",
    "hexdigest",
    "index",
    "info",
    "insert",
    "intersection",
    "isEnabledFor",
    "is_integer",
    "isalnum",
    "isalpha",
    "isascii",
    "isdecimal",
    "isdigit",
    "isidentifier",
    "isnumeric",
    "isoformat",
    "isoweekday",
    "issubset",
    "items",
    "join",
    "keys",
    "ljust",
    "lower",
    "lstrip",
    "match",
    "partition",
    "pop",
    "popitem",
    "popleft",
    "popmap",
    "pushmap",
    "remove",
    "removeprefix",
    "removesuffix",
    "replace",
    "reverse",
    "rfind",
    "rindex",
    "rjust",
    "rpartition",
    "rsplit",
    "rstrip",
    "search",
    "setdefault",
    "sort",
    "split",
    "splitlines",
    "start",
    "startswith",
    "strftime",
    "strip",
    "sub",
    "timestamp",
    "to_bytes",
    "toordinal",
    "total_seconds",
    "union",
    "update",
    "upper",
    "values",
    "warning",
    "weekday",
    "zfill",
];

/// `str.isspace` of a character, and what `\s` of a pattern takes.
pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// The lines of a text, with what ends them if that is `kept`. More than a newline
/// ends one, and at the end of the text none begins.
fn lines(text: &str, kept: bool) -> Vec<&str> {
    const ENDS: [char; 10] = [
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    let (mut rest, mut out) = (text, Vec::new());
    while !rest.is_empty() {
        let end = rest.find(ENDS).unwrap_or(rest.len());
        let (line, after) = rest.split_at(end);
        let ended = match after.chars().next() {
            Some('\r') if after.starts_with("\r\n") => 2,
            Some(c) => c.len_utf8(),
            None => 0,
        };
        out.push(if kept { &rest[..end + ended] } else { line });
        rest = &rest[end + ended..];
    }
    out
}

/// The part of a text that `find` and its like look in, and how many characters are before
/// it. None when it ends before it begins.
fn between(text: &str, start: Option<Value>, end: Option<Value>) -> R<Option<(usize, &str)>> {
    let all = text.chars().count();
    let place = |given: Option<Value>, otherwise: usize| match given {
        None | Some(Value::None) => Ok(otherwise),
        Some(Value::Int(at)) if at < 0 => {
            let back = usize::try_from(at.unsigned_abs()).unwrap_or(usize::MAX);
            Ok(all.saturating_sub(back))
        }
        Some(Value::Int(at)) => Ok(usize::try_from(at).unwrap_or(usize::MAX)),
        Some(Value::Bool(at)) => Ok(usize::from(at)),
        Some(_) => Err(Exc::type_error(
            "slice indices must be integers or None or have an __index__ method",
        )),
    };
    let (start, end) = (place(start, 0)?, place(end, all)?.min(all));
    if start > end {
        return Ok(None);
    }
    let byte = |at: usize| {
        text.char_indices()
            .nth(at)
            .map_or(text.len(), |(byte, _)| byte)
    };
    Ok(Some((start, &text[byte(start)..byte(end)])))
}

/// The words of a text, of which the last of `most + 1` is all that is left; from
/// its end when `backwards`.
fn words(text: &str, most: usize, backwards: bool) -> Vec<&str> {
    let (mut rest, mut out) = (text, Vec::new());
    loop {
        rest = if backwards {
            rest.trim_end_matches(is_space)
        } else {
            rest.trim_start_matches(is_space)
        };
        if rest.is_empty() {
            return out;
        }
        let end = if out.len() == most {
            None
        } else if backwards {
            rest.char_indices().rev().find(|(_, c)| is_space(*c))
        } else {
            rest.char_indices().find(|(_, c)| is_space(*c))
        };
        let Some((at, c)) = end else {
            out.push(rest);
            return out;
        };
        let (before, after) = (&rest[..at], &rest[at + c.len_utf8()..]);
        let word;
        (word, rest) = if backwards {
            (after, before)
        } else {
            (before, after)
        };
        out.push(word);
    }
}

fn text(value: &Value) -> R<Rc<str>> {
    match value {
        Value::Str(s) | Value::Markup(s) => Ok(Rc::clone(s)),
        other => Err(Exc::type_error(format!(
            "expected str, got {}",
            other.type_name()
        ))),
    }
}

/// Whether a value has `__contains__`. `d.values()` has none, though `in` looks
/// through it.
fn holds(value: &Value) -> bool {
    matches!(
        value,
        Value::Str(_)
            | Value::Tuple(_)
            | Value::List(_)
            | Value::Dict(_)
            | Value::FrozenDict(_)
            | Value::Set(_)
            | Value::FrozenSet(_)
            | Value::View(_, Part::Keys | Part::Items)
            | Value::Fields(..)
    )
}

/// Whether a value has the special method, where that is one of [`NAMES`]. Every
/// other name is answered by [`call`].
pub(crate) fn has_special(value: &Value, name: &str) -> bool {
    match name {
        "__contains__" => holds(value),
        "__getitem__" => matches!(
            value,
            Value::Str(_)
                | Value::Tuple(_)
                | Value::List(_)
                | Value::Dict(_)
                | Value::FrozenDict(_)
        ),
        _ => true,
    }
}

/// `encoding` or `errors` as `function` is given it: a text, which any kind of
/// text is, looked at in its turn, its type before what it holds.
pub(crate) fn codec(function: &str, what: &str, given: Option<Value>) -> R<Option<Rc<str>>> {
    match given {
        None => Ok(None),
        Some(Value::Str(given) | Value::Markup(given)) if given.contains('\0') => {
            Err(Exc::new("ValueError", "embedded null character"))
        }
        Some(Value::Str(given) | Value::Markup(given)) => Ok(Some(given)),
        Some(other) => {
            let of = match &other {
                Value::None => "None",
                other => other.type_name(),
            };
            let why = format!("{function}() argument '{what}' must be str, not {of}");
            Err(Exc::type_error(why))
        }
    }
}

/// `value.name(...)` for a value that is not a record.
pub fn call(ctx: &Ctx, value: &Value, name: &'static str, args: Args) -> R {
    if let (Value::ExitStack(stack), "enter_context") = (value, name) {
        return crate::context::enter_context(ctx, stack, args);
    }
    if let (Value::Str(template), "format") = (value, name) {
        return crate::format::template(template, &args);
    }
    if let Value::Markup(text) = value {
        return crate::markup::method(ctx, text, name, args);
    }
    let mut p = Params::new(name, args);
    let missing = || ops::no_attribute(value, name);
    if matches!(name, "__contains__" | "__getitem__") && has_special(value, name) {
        let item = p.positional_only();
        p.finish()?;
        let item = item.ok_or_else(|| {
            Exc::type_error(format!("{name}() takes exactly one argument (0 given)"))
        })?;
        return match name {
            "__contains__" => ops::contains(ctx, value, &item).map(Value::Bool),
            "__getitem__" => ops::getitem(ctx, value, &item),
            _ => Err(missing()),
        };
    }
    let out = match value {
        Value::Fields(model, names) => match name {
            "get" => {
                let key = p.required("key")?;
                let default = p.optional("default")?.unwrap_or(Value::None);
                if ops::contains(ctx, value, &key)? {
                    ops::getitem(ctx, value, &key)?
                } else {
                    default
                }
            }
            // The fields of a model do not change, so a view of all of them
            // stays right.
            "keys" | "values" | "items" => {
                let names = names
                    .as_ref()
                    .ok_or_else(|| Exc::not_lowered(format!("the fields of {model}")))?;
                let mut fields = crate::Dict::default();
                for name in names.iter() {
                    let field = Value::Field(Rc::new((Rc::clone(model), Rc::clone(name))));
                    fields.insert(Value::Str(Rc::clone(name)), field)?;
                }
                let part = match name {
                    "keys" => Part::Keys,
                    "values" => Part::Values,
                    _ => Part::Items,
                };
                Value::View(Rc::new(std::cell::RefCell::new(fields)), part)
            }
            _ => return Err(Exc::not_lowered(format!("_fields.{name}()"))),
        },
        Value::Dict(d) => match name {
            "get" => {
                let key = Key::new(p.required("key")?)?;
                let default = p.optional("default")?.unwrap_or(Value::None);
                d.borrow().map.get(&key).cloned().unwrap_or(default)
            }
            "items" => Value::View(Rc::clone(d), Part::Items),
            "keys" => Value::View(Rc::clone(d), Part::Keys),
            "values" => Value::View(Rc::clone(d), Part::Values),
            "pop" => {
                let key = p.required("key")?;
                let default = p.optional("default")?;
                let hashed = Key::new(key.clone())?;
                let removed = d.borrow_mut().map.shift_remove(&hashed);
                removed
                    .or(default)
                    .ok_or_else(|| Exc::new("KeyError", crate::format::repr(&key)))?
            }
            "popitem" => {
                let last = d.borrow_mut().map.pop();
                let (key, value) =
                    last.ok_or_else(|| Exc::new("KeyError", "popitem(): dictionary is empty"))?;
                Value::tuple(vec![key.0, value])
            }
            "setdefault" => {
                let key = Key::new(p.required("key")?)?;
                let default = p.optional("default")?.unwrap_or(Value::None);
                d.borrow_mut().map.entry(key).or_insert(default).clone()
            }
            "update" => {
                let source = p.positional_only();
                let mut args = Args::new();
                if let Some(source) = source {
                    args = args.pos(source);
                }
                let new = crate::builtins::call(ctx, "dict", args.star_kw(&p.kwargs()?)?)?;
                let new = new.with_dict(Clone::clone);
                d.borrow_mut().map.extend(new.map);
                Value::None
            }
            "copy" => Value::dict(d.borrow().clone()),
            "clear" => {
                d.borrow_mut().map.clear();
                Value::None
            }
            _ => return Err(missing()),
        },
        Value::FrozenDict(d) => match name {
            "get" => {
                let key = Key::new(p.required("key")?)?;
                let default = p.optional("default")?.unwrap_or(Value::None);
                d.map.get(&key).cloned().unwrap_or(default)
            }
            // The dictionary cannot change, so a copy of it is a live view.
            "items" | "keys" | "values" => {
                let part = match name {
                    "items" => Part::Items,
                    "keys" => Part::Keys,
                    _ => Part::Values,
                };
                Value::View(Rc::new(std::cell::RefCell::new((**d).clone())), part)
            }
            _ => return Err(missing()),
        },
        Value::List(l) => match name {
            "append" => {
                let item = p.required("object")?;
                l.borrow_mut().push(item);
                Value::None
            }
            "extend" => {
                let items = iter(&p.required("iterable")?)?.collect()?;
                l.borrow_mut().extend(items);
                Value::None
            }
            "insert" => {
                let (at, item) = (p.required("index")?, p.required("object")?);
                let Value::Int(at) = at else {
                    return Err(Exc::type_error("index must be an integer"));
                };
                let mut l = l.borrow_mut();
                let at = if at < 0 {
                    l.len()
                        .saturating_sub(usize::try_from(at.unsigned_abs()).unwrap_or(usize::MAX))
                } else {
                    usize::try_from(at).unwrap_or(usize::MAX).min(l.len())
                };
                l.insert(at, item);
                Value::None
            }
            // Of a `collections.deque`, which is a list here.
            "popleft" => {
                p.nothing_left()?;
                let at = Value::Int(0);
                let item = ops::getitem(ctx, value, &at)?;
                ops::delitem(value, &at)?;
                item
            }
            "pop" => {
                let at = p.optional("index")?.unwrap_or(Value::Int(-1));
                let item = ops::getitem(ctx, value, &at)?;
                ops::delitem(value, &at)?;
                item
            }
            "remove" => {
                let item = p.required("value")?;
                let at = l.borrow().iter().position(|v| v.py_eq(&item));
                let at =
                    at.ok_or_else(|| Exc::new("ValueError", "list.remove(x): x not in list"))?;
                l.borrow_mut().remove(at);
                Value::None
            }
            "index" => {
                let item = p.required("value")?;
                let at = l.borrow().iter().position(|v| v.py_eq(&item));
                let at = at.ok_or_else(|| Exc::new("ValueError", "value is not in list"))?;
                Value::Int(i64::try_from(at).map_err(|_| Exc::not_lowered("index()"))?)
            }
            "count" => {
                let item = p.required("value")?;
                let n = l.borrow().iter().filter(|v| v.py_eq(&item)).count();
                Value::Int(i64::try_from(n).map_err(|_| Exc::not_lowered("count()"))?)
            }
            "sort" => {
                let key = p.keyword_only("key").unwrap_or(Value::None);
                let reverse = p.keyword_only("reverse").is_some_and(|v| v.truthy());
                let items = l.borrow().clone();
                let sorted = crate::builtins::sort(ctx, items, &key, reverse)?;
                *l.borrow_mut() = sorted;
                Value::None
            }
            "reverse" => {
                l.borrow_mut().reverse();
                Value::None
            }
            "copy" => Value::list(l.borrow().clone()),
            "clear" => {
                l.borrow_mut().clear();
                Value::None
            }
            _ => return Err(missing()),
        },
        Value::Tuple(t) => match name {
            "index" => {
                let item = p.required("value")?;
                let at = t.iter().position(|v| v.py_eq(&item));
                let at = at.ok_or_else(|| Exc::new("ValueError", "value is not in tuple"))?;
                Value::Int(i64::try_from(at).map_err(|_| Exc::not_lowered("index()"))?)
            }
            "count" => {
                let item = p.required("value")?;
                let n = t.iter().filter(|v| v.py_eq(&item)).count();
                Value::Int(i64::try_from(n).map_err(|_| Exc::not_lowered("count()"))?)
            }
            _ => return Err(missing()),
        },
        // What only reads is the same for both kinds of set.
        Value::Set(_) | Value::FrozenSet(_)
            if matches!(
                name,
                "copy" | "issubset" | "union" | "difference" | "intersection"
            ) =>
        {
            let own = value.with_set(Clone::clone);
            let others = iter(&p.varargs())?.collect()?;
            let out = match name {
                "issubset" => {
                    let [other] = &*others else {
                        return Err(Exc::type_error("issubset() takes exactly one argument"));
                    };
                    let other = as_set(other)?;
                    p.finish()?;
                    return Ok(Value::Bool(own.keys().all(|k| other.has(k))));
                }
                "copy" if !others.is_empty() => {
                    return Err(Exc::type_error("copy() takes no arguments"));
                }
                "copy" => own.copy(),
                "union" => {
                    let mut out = own.copy();
                    for more in &others {
                        if !same_object(value, more) {
                            out.take_in(source(more)?);
                        }
                    }
                    out
                }
                "intersection" => {
                    let mut out = None;
                    for other in &others {
                        let so = out.as_ref().unwrap_or(&own);
                        // Only the first of them can be the set itself.
                        let same = out.is_none() && same_object(value, other);
                        out = Some(intersected(so, other, same)?);
                    }
                    out.unwrap_or_else(|| own.copy())
                }
                _ => {
                    let mut others = others.iter();
                    match others.next() {
                        None => own.copy(),
                        Some(first) => {
                            let mut out = without(&own, first)?;
                            for other in others {
                                remove_all(&mut out, other)?;
                            }
                            out
                        }
                    }
                }
            };
            match value {
                Value::FrozenSet(_) => Value::FrozenSet(Rc::new(out)),
                _ => Value::set(out),
            }
        }
        Value::Set(s) => match name {
            "add" => {
                let key = Key::new(p.required("elem")?)?;
                s.borrow_mut().add(key);
                Value::None
            }
            "discard" | "remove" => {
                let elem = p.required("elem")?;
                let found = s.borrow_mut().discard(&Key::new(elem.clone())?);
                if !found && name == "remove" {
                    return Err(Exc::new("KeyError", crate::format::repr(&elem)));
                }
                Value::None
            }
            "update" => {
                for more in iter(&p.varargs())?.collect()? {
                    // A set takes nothing in from itself.
                    if same_object(value, &more) {
                        continue;
                    }
                    // A set or a dictionary is taken in as it is now. Of
                    // anything else each item goes in as it comes, and the
                    // set is not held while the next one is asked for, which
                    // may read the set.
                    if matches!(more, Value::Set(_) | Value::FrozenSet(_)) || is_plain_dict(&more) {
                        let from = source(&more)?;
                        s.borrow_mut().take_in(from);
                        continue;
                    }
                    let mut items = iter(&more)?;
                    while let Some(item) = items.next()? {
                        let key = Key::new(item)?;
                        s.borrow_mut().add(key);
                    }
                }
                Value::None
            }
            "clear" => {
                s.borrow_mut().clear();
                Value::None
            }
            _ => return Err(missing()),
        },
        // As UTF-8, which is what it is where nothing else is said.
        Value::Bytes(b) if name == "decode" => {
            let named = p.optional("encoding")?.map(|e| text(&e)).transpose()?;
            if named.is_some_and(|named| !matches!(&*named, "utf-8" | "utf8" | "UTF-8")) {
                return Err(Exc::not_lowered("decode() of anything but UTF-8"));
            }
            if p.optional("errors")?.is_some() {
                return Err(Exc::not_lowered("decode() with errors="));
            }
            match std::str::from_utf8(b) {
                Ok(decoded) => Value::str(decoded),
                Err(_) => return Err(Exc::not_lowered("decode() of what is not UTF-8")),
            }
        }
        Value::Str(s) => match name {
            "startswith" | "endswith" => {
                let prefix = p.required("prefix")?;
                let test = |v: &Value| {
                    text(v).map(|t| {
                        if name == "startswith" {
                            s.starts_with(&*t)
                        } else {
                            s.ends_with(&*t)
                        }
                    })
                };
                Value::Bool(match &prefix {
                    Value::Tuple(options) => options
                        .iter()
                        .map(test)
                        .collect::<R<Vec<_>>>()?
                        .contains(&true),
                    one => test(one)?,
                })
            }
            "join" => {
                let parts = iter(&p.required("iterable")?)?
                    .collect()?
                    .iter()
                    .map(text)
                    .collect::<R<Vec<_>>>()?;
                Value::str(parts.join(s))
            }
            "lower" => Value::str(s.to_lowercase()),
            "isdigit" => {
                if s.chars().any(|c| !c.is_ascii() && c.is_numeric()) {
                    return Err(Exc::not_lowered("isdigit() beyond ASCII"));
                }
                Value::Bool(!s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
            }
            "isascii" => Value::Bool(s.is_ascii()),
            "find" | "rfind" | "index" | "rindex" => {
                let part = text(&p.required("sub")?)?;
                let within = between(s, p.optional("start")?, p.optional("end")?)?;
                let at = within.and_then(|(before, s)| {
                    let at = match name {
                        "find" | "index" => s.find(&*part),
                        _ => s.rfind(&*part),
                    };
                    at.map(|at| before + s[..at].chars().count())
                });
                if at.is_none() && name.ends_with("index") {
                    return Err(Exc::new("ValueError", "substring not found"));
                }
                let at = at.map_or(Ok(-1), i64::try_from);
                Value::Int(at.map_err(|_| Exc::not_lowered("a position"))?)
            }
            "count" => {
                let part = text(&p.required("sub")?)?;
                let within = between(s, p.optional("start")?, p.optional("end")?)?;
                let n = within.map_or(0, |(_, s)| s.matches(&*part).count());
                Value::Int(i64::try_from(n).map_err(|_| Exc::not_lowered("count()"))?)
            }
            "isidentifier" => {
                let mut chars = s.chars();
                let start = |c| c == '_' || unicode_ident::is_xid_start(c);
                Value::Bool(
                    chars.next().is_some_and(start) && chars.all(unicode_ident::is_xid_continue),
                )
            }
            "isalnum" | "isalpha" | "isdecimal" | "isnumeric" => {
                if !s.is_ascii() {
                    return Err(Exc::not_lowered(format!("{name}() beyond ASCII")));
                }
                let fits = match name {
                    "isalnum" => |c: &u8| c.is_ascii_alphanumeric(),
                    "isalpha" => |c: &u8| c.is_ascii_alphabetic(),
                    _ => |c: &u8| c.is_ascii_digit(),
                };
                Value::Bool(!s.is_empty() && s.as_bytes().iter().all(fits))
            }
            "removeprefix" | "removesuffix" => {
                let part = p.positional_only().ok_or_else(|| {
                    Exc::type_error(format!("str.{name}() takes exactly one argument (0 given)"))
                })?;
                let part = text(&part)?;
                let rest = if name == "removeprefix" {
                    s.strip_prefix(&*part)
                } else {
                    s.strip_suffix(&*part)
                };
                Value::str(rest.unwrap_or(s))
            }
            "encode" => {
                let to = codec("encode", "encoding", p.optional("encoding")?)?;
                let errors_given = codec("encode", "errors", p.optional("errors")?)?;
                p.nothing_left()?;
                if to
                    .as_deref()
                    .is_some_and(|to| matches!(to, "ascii" | "ASCII"))
                {
                    if errors_given.is_some() {
                        return Err(Exc::not_lowered("encode() to ASCII with errors="));
                    }
                    let Some((at, c)) = s.chars().enumerate().find(|(_, c)| !c.is_ascii()) else {
                        return Ok(Value::Bytes(s.as_bytes().into()));
                    };
                    // All that cannot be written from there on is named at once.
                    let more = s.chars().skip(at + 1).take_while(|c| !c.is_ascii()).count();
                    let what = if more == 0 {
                        let shown = match u32::from(c) {
                            code @ ..=0xff => format!("\\x{code:02x}"),
                            code @ ..=0xffff => format!("\\u{code:04x}"),
                            code => format!("\\U{code:08x}"),
                        };
                        format!("character '{shown}' in position {at}")
                    } else {
                        format!("characters in position {at}-{}", at + more)
                    };
                    return Err(Exc::new(
                        "UnicodeEncodeError",
                        format!("'ascii' codec can't encode {what}: ordinal not in range(128)"),
                    ));
                }
                if to.is_some_and(|to| !matches!(&*to, "utf-8" | "utf8" | "UTF-8")) {
                    return Err(Exc::not_lowered("encode() to anything but UTF-8"));
                }
                // All that a text holds can be written so, whatever is to be
                // done about what cannot.
                Value::Bytes(s.as_bytes().into())
            }
            "splitlines" => {
                let kept = p.optional("keepends")?.is_some_and(|v| v.truthy());
                Value::list(lines(s, kept).into_iter().map(Value::str).collect())
            }
            "partition" | "rpartition" => {
                // The separator has no name.
                let sep = match p.positional_only() {
                    Some(Value::Str(sep)) => sep,
                    Some(other) => {
                        return Err(Exc::type_error(format!(
                            "must be str, not {}",
                            other.type_name()
                        )));
                    }
                    None => {
                        return Err(Exc::type_error(format!(
                            "str.{name}() takes exactly one argument (0 given)"
                        )));
                    }
                };
                if sep.is_empty() {
                    return Err(Exc::new("ValueError", "empty separator"));
                }
                let found = if name == "partition" {
                    s.split_once(&*sep)
                } else {
                    s.rsplit_once(&*sep)
                };
                let parts = match (found, name) {
                    (Some((before, after)), _) => [before, &*sep, after],
                    (None, "partition") => [&**s, "", ""],
                    (None, _) => ["", "", &**s],
                };
                Value::tuple(parts.into_iter().map(Value::str).collect())
            }
            "ljust" | "rjust" | "zfill" => {
                let width = p.required("width")?;
                let Value::Int(width) = width else {
                    return Err(Exc::type_error("the width must be an integer"));
                };
                let by = match p.optional("fillchar")? {
                    _ if name == "zfill" => "0".into(),
                    None => " ".into(),
                    Some(by) => text(&by)?,
                };
                if by.chars().count() != 1 {
                    return Err(Exc::type_error(
                        "The fill character must be exactly one character long",
                    ));
                }
                let missing = usize::try_from(width).unwrap_or(0);
                let fill = by.repeat(missing.saturating_sub(s.chars().count()));
                Value::str(match name {
                    "ljust" => format!("{s}{fill}"),
                    "zfill" if s.starts_with(['+', '-']) => {
                        format!("{}{fill}{}", &s[..1], &s[1..])
                    }
                    _ => format!("{fill}{s}"),
                })
            }
            "upper" => Value::str(s.to_uppercase()),
            "strip" | "lstrip" | "rstrip" => {
                let chars = p.optional("chars")?.filter(|v| !v.is_none());
                let set = chars.map(|c| text(&c)).transpose()?;
                let drop = |c: char| set.as_ref().map_or(is_space(c), |s| s.contains(c));
                Value::str(match name {
                    "strip" => s.trim_matches(drop),
                    "lstrip" => s.trim_start_matches(drop),
                    _ => s.trim_end_matches(drop),
                })
            }
            "replace" => {
                let (from, to) = (text(&p.required("old")?)?, text(&p.required("new")?)?);
                Value::str(s.replace(&*from, &to))
            }
            "split" | "rsplit" => {
                let sep = p.optional("sep")?.filter(|v| !v.is_none());
                let sep = sep.map(|sep| text(&sep)).transpose()?;
                if sep.as_deref().is_some_and(str::is_empty) {
                    return Err(Exc::new("ValueError", "empty separator"));
                }
                let most = match p.optional("maxsplit")? {
                    None => usize::MAX,
                    // A negative one is no limit.
                    Some(Value::Int(n)) => usize::try_from(n).unwrap_or(usize::MAX),
                    Some(Value::Bool(one)) => one.into(),
                    _ => return Err(Exc::type_error("maxsplit must be an integer")),
                };
                let mut parts = match (&sep, name == "rsplit") {
                    (Some(sep), false) => s.splitn(most.saturating_add(1), &**sep).collect(),
                    (Some(sep), true) => s.rsplitn(most.saturating_add(1), &**sep).collect(),
                    (None, backwards) => words(s, most, backwards),
                };
                if name == "rsplit" {
                    parts.reverse();
                }
                Value::list(parts.into_iter().map(Value::str).collect())
            }
            _ => return Err(missing()),
        },
        Value::Sql(sql) if name == "join" => {
            let args = iter(&p.required("args")?)?.collect()?;
            match &*args {
                [only @ Value::Sql(_)] => only.clone(),
                _ => Value::Sql(Rc::new(sql.join(args))),
            }
        }
        // What a program logs is no part of its result.
        Value::Logger if name == "isEnabledFor" => {
            p.required("level")?;
            Value::Bool(false)
        }
        Value::Logger
            if matches!(
                name,
                "critical" | "debug" | "error" | "exception" | "info" | "warning"
            ) =>
        {
            p.varargs();
            p.kwargs()?;
            Value::None
        }
        Value::Pattern(pattern) => {
            crate::regex::method(ctx, pattern, name, &mut p)?.ok_or_else(missing)?
        }
        Value::Match(found) => found.call(name, &mut p)?.ok_or_else(missing)?,
        Value::StackMap(maps) => match name {
            "pushmap" => {
                let map = p.optional("m")?.filter(|m| !m.is_none());
                let map = map.unwrap_or_else(|| Value::dict(crate::Dict::default()));
                maps.borrow_mut().push(map);
                Value::None
            }
            "popmap" => {
                let last = maps.borrow_mut().pop();
                last.ok_or_else(|| Exc::new("IndexError", "pop from empty list"))?
            }
            _ => return Err(missing()),
        },
        Value::Date(d) => crate::date::method(*d, name, &mut p)?.ok_or_else(missing)?,
        Value::DateTime(d) => match crate::date::moment(d, name, &mut p)? {
            Some(value) => value,
            None => return Err(Exc::not_lowered(format!("datetime.{name}()"))),
        },
        Value::Digest(digest) if name == "hexdigest" => {
            let mut text = String::new();
            for byte in &**digest {
                let _ = write!(text, "{byte:02x}");
            }
            Value::str(text)
        }
        Value::Span(span) if name == "total_seconds" => {
            Value::Float(crate::date::total_seconds(*span)?)
        }
        Value::Float(f) if name == "is_integer" => Value::Bool(f.is_finite() && f.fract() == 0.0),
        Value::Int(_) if name == "is_integer" => Value::Bool(true),
        Value::Int(i) if name == "to_bytes" => {
            let length = p.optional("length")?.unwrap_or(Value::Int(1));
            let order = p.optional("byteorder")?.unwrap_or(Value::str("big"));
            let signed = p
                .keyword_only("signed")
                .is_some_and(|signed| signed.truthy());
            p.nothing_left()?;
            let (Value::Int(length), Value::Str(order)) = (&length, &order) else {
                return Err(Exc::not_lowered("to_bytes() of these"));
            };
            // Python looks at the order first, then at the length.
            if !matches!(&**order, "little" | "big") {
                let why = "byteorder must be either 'little' or 'big'";
                return Err(Exc::new("ValueError", why));
            }
            if *length < 0 {
                let why = "length argument must be non-negative";
                return Err(Exc::new("ValueError", why));
            }
            if signed {
                return Err(Exc::not_lowered("to_bytes() with a sign"));
            }
            let number = u64::try_from(*i)
                .map_err(|_| Exc::new("OverflowError", "can't convert negative int to unsigned"))?;
            let Ok(length @ 0..=8) = usize::try_from(*length) else {
                return Err(Exc::not_lowered(format!("to_bytes() of {length} bytes")));
            };
            let all = number.to_le_bytes();
            let (bytes, left) = all.split_at(length);
            if left.iter().any(|byte| *byte != 0) {
                return Err(Exc::new("OverflowError", "int too big to convert"));
            }
            let mut bytes = bytes.to_vec();
            if &**order == "big" {
                bytes.reverse();
            }
            Value::Bytes(bytes.into())
        }
        _ => return Err(missing()),
    };
    p.finish()?;
    Ok(out)
}

/// Where a generator's items go one by one, because Python takes each before
/// it asks for the next: `list.extend`, `set.update` and `dict.update`.
pub struct Feed<'a> {
    to: &'a Value,
}

impl<'a> Feed<'a> {
    /// Whether it takes the items one by one, whatever they are asked for.
    pub fn is_for(to: &Value) -> bool {
        matches!(to, Value::List(_) | Value::Set(_) | Value::Dict(_))
    }

    pub fn new(to: &'a Value, name: &str) -> R<Self> {
        match (to, name) {
            (Value::List(_), "extend") | (Value::Set(_) | Value::Dict(_), "update") => {
                Ok(Self { to })
            }
            // What a class does with the generator is its own.
            (Value::Instance(i), _) if class::attr(&i.ctx()?, to, name)?.is_some() => Err(
                Exc::not_lowered(format!("a generator for {name}() of '{}'", to.type_name())),
            ),
            _ => Err(ops::no_attribute(to, name)),
        }
    }

    pub fn push(&self, item: Value) -> R<()> {
        match self.to {
            Value::List(l) => l.borrow_mut().push(item),
            Value::Set(s) => {
                let key = Key::new(item)?;
                s.borrow_mut().add(key);
            }
            Value::Dict(d) => {
                let mut pair = ops::unpack(&item, 2)?;
                if let (Some(key), Some(value)) = (pair.next(), pair.next()) {
                    d.borrow_mut().insert(key, value)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Whether two values are one set.
fn same_object(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Set(a), Value::Set(b)) => Rc::ptr_eq(a, b),
        (Value::FrozenSet(a), Value::FrozenSet(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}

/// What can be asked for its items, as a set that is only read.
fn as_set(value: &Value) -> R<Set> {
    match value {
        Value::Set(_) | Value::FrozenSet(_) => Ok(value.with_set(Clone::clone)),
        other => Set::collect(crate::iter(other)?.collect()?),
    }
}

/// What a set takes in with `update`.
pub(crate) enum Source {
    /// Another set, as a whole.
    Set(Set),
    /// The keys of a plain dictionary, which room is made for at once.
    Keys(Vec<Key>),
    /// Anything else, one item after the other.
    Items(Vec<Key>),
}

impl Set {
    /// `self.update(from)`.
    pub(crate) fn take_in(&mut self, from: Source) {
        match from {
            Source::Set(other) => self.update(&other),
            Source::Keys(keys) => self.update_from_keys(keys),
            Source::Items(keys) => keys.into_iter().for_each(|key| self.add(key)),
        }
    }
}

/// Whether a value is a plain dictionary and nothing more: CPython knows how
/// many keys such a one has before it goes through them.
fn is_plain_dict(value: &Value) -> bool {
    matches!(value, Value::Dict(d) if d.borrow().factory.is_none())
}

/// What `set.update(from)` takes in, asked for in full.
pub(crate) fn source(from: &Value) -> R<Source> {
    if matches!(from, Value::Set(_) | Value::FrozenSet(_)) {
        return Ok(Source::Set(from.with_set(Clone::clone)));
    }
    if let (true, Value::Dict(d)) = (is_plain_dict(from), from) {
        return Ok(Source::Keys(d.borrow().map.keys().cloned().collect()));
    }
    let items = crate::iter(from)?.collect()?;
    let keys = items.into_iter().map(Key::new).collect::<R<_>>()?;
    Ok(Source::Items(keys))
}

/// `so & other`, where `same` says that the two are one object.
fn intersected(so: &Set, other: &Value, same: bool) -> R<Set> {
    if same {
        return Ok(so.copy());
    }
    if matches!(other, Value::Set(_) | Value::FrozenSet(_)) {
        // As the other set is now, and not held while it is asked: comparing
        // an item may change it.
        let other = other.with_set(Clone::clone);
        return Ok(so.intersection(&other));
    }
    // Of anything else, what the set has of it, in the order it comes.
    let mut out = Set::default();
    for item in crate::iter(other)?.collect()? {
        let key = Key::new(item)?;
        if so.has(&key) {
            out.add(key);
        }
    }
    Ok(out)
}

/// `so - other`.
fn without(so: &Set, other: &Value) -> R<Set> {
    if matches!(other, Value::Set(_) | Value::FrozenSet(_)) {
        let other = other.with_set(Clone::clone);
        return Ok(so.difference(&other));
    }
    if let (true, Value::Dict(d)) = (is_plain_dict(other), other) {
        // As the dictionary is now, and not held while it is asked: hashing
        // a key may change it.
        let map = d.borrow().map.clone();
        // Unless the set is much larger than the dictionary, what the
        // dictionary has not, one item after the other.
        if (so.len() >> 2) <= map.len() {
            let kept = so.keys().filter(|key| !map.contains_key(*key));
            let kept: Vec<Value> = kept.map(|key| key.0.clone()).collect();
            return Set::collect(kept);
        }
    }
    let mut out = so.copy();
    remove_all(&mut out, other)?;
    Ok(out)
}

/// `so.difference_update(other)`.
fn remove_all(so: &mut Set, other: &Value) -> R<()> {
    if matches!(other, Value::Set(_) | Value::FrozenSet(_)) {
        let other = other.with_set(Clone::clone);
        so.difference_update(&other);
        return Ok(());
    }
    for item in crate::iter(other)?.collect()? {
        so.discard(&Key::new(item)?);
    }
    // As after any taking out, also one item after the other.
    so.tidy();
    Ok(())
}
