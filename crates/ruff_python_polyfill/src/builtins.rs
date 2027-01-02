//! Builtin and standard-library functions and types, by qualified name.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::num::IntErrorKind;
use std::rc::Rc;

use hmac::{Hmac, Mac as _};
use sha2::{Digest as _, Sha256};

use crate::call::{Args, Ctx, PARTIAL, Params, call as call_value};
use crate::iter::{Iter, Later, Part, Pulled, iter};
use crate::ops::{self, Op};
use crate::value::{Dict, Exc, R, Set, Value};

/// Every name [`call`] answers. A compiler resolves a name to one of these or
/// reports it; there is no fallback.
pub const NAMES: &[&str] = &[
    "abs",
    "all",
    "any",
    "ast.literal_eval",
    "binascii.crc32",
    "base64.urlsafe_b64encode",
    "bool",
    "bytearray",
    "bytes",
    "bytes.fromhex",
    "calendar.isleap",
    "calendar.monthrange",
    "calendar.weekday",
    "callable",
    "chr",
    "collections.Counter",
    "collections.OrderedDict",
    "collections.defaultdict",
    "collections.deque",
    "contextlib.ExitStack",
    "contextlib.nullcontext",
    "contextlib.suppress",
    "copy.copy",
    "copy.deepcopy",
    "datetime.date",
    "datetime.date.fromisoformat",
    "datetime.date.today",
    "datetime.datetime",
    "datetime.datetime.combine",
    "datetime.datetime.min.time",
    "datetime.datetime.fromisoformat",
    "datetime.datetime.now",
    "datetime.datetime.strptime",
    "datetime.datetime.timestamp",
    "datetime.time.max",
    "datetime.time.min",
    "datetime.timedelta",
    "dateutil.relativedelta.relativedelta",
    "dict",
    "dict.fromkeys",
    "divmod",
    "enumerate",
    "eval",
    "filter",
    "float",
    "frozenset",
    "functools.partial",
    "functools.reduce",
    "getattr",
    "hasattr",
    "hash",
    "hashlib.sha256",
    "hmac.new",
    "id",
    "int",
    "isinstance",
    "issubclass",
    "iter",
    "itertools.chain",
    "itertools.chain.from_iterable",
    "itertools.count",
    "itertools.islice",
    "itertools.repeat",
    "itertools.starmap",
    "itertools.tee",
    "itertools.zip_longest",
    "json.dumps",
    "json.loads",
    "len",
    "list",
    "logging.getLogger",
    "map",
    "markupsafe.Markup",
    "markupsafe.escape",
    "markupsafe.escape_silent",
    "math.ceil",
    "math.copysign",
    "math.floor",
    "math.isclose",
    "math.log10",
    "math.log2",
    "math.sqrt",
    "math.trunc",
    "max",
    "memoryview",
    "min",
    "next",
    "object",
    "float.__new__",
    "object.__new__",
    "object.__setattr__",
    "odoo.Command.clear",
    "odoo.Command.create",
    "odoo.Command.delete",
    "odoo.Command.link",
    "odoo.Command.set",
    "odoo.Command.unlink",
    "odoo.Command.update",
    "odoo.Model",
    "odoo.Domain",
    "odoo.Domain.AND",
    "odoo.Domain.OR",
    "odoo.Environment",
    "odoo.SQL",
    "odoo.SQL.identifier",
    "odoo.fields.Date.context_today",
    "odoo.fields.Date.from_string",
    "odoo.fields.Date.to_date",
    "odoo.fields.Date.to_string",
    "odoo.fields.Date.today",
    "odoo.frozendict",
    "odoo.tools.config",
    "odoo.tools.misc.StackMap",
    "odoo.translate",
    "odoo.translate.module",
    "odoo.translate.source",
    "odoo.translate.text",
    "operator.add",
    "operator.and_",
    "operator.eq",
    "operator.ge",
    "operator.gt",
    "operator.is_",
    "operator.is_not",
    "operator.le",
    "operator.lt",
    "operator.mul",
    "operator.ne",
    "operator.or_",
    "operator.sub",
    "ord",
    "range",
    "re.compile",
    "re.escape",
    "re.findall",
    "re.finditer",
    "re.fullmatch",
    "re.match",
    "re.search",
    "re.split",
    "re.sub",
    "repr",
    "reversed",
    "round",
    "set",
    "sorted",
    "str",
    "sum",
    "sys.getdefaultencoding",
    "textwrap.shorten",
    "tuple",
    "type",
    "types.MappingProxyType",
    // A class that nothing is of: what a program asks `isinstance` of and
    // never has.
    "typing.Never",
    "warnings.warn",
    "urllib.parse.unquote",
    "urllib.parse.unquote_plus",
    "urllib.parse.urlencode",
    "urllib.parse.urlsplit",
    "urllib.parse.urlunsplit",
    "zip",
];

/// Names that are a value, not a callable.
pub const CONSTANTS: &[&str] = &[
    // For a name of the application that has nothing here.
    "None",
    "NotImplemented",
    "datetime.date.max",
    "datetime.date.min",
    "datetime.datetime.min",
    "datetime.timezone.utc",
    "logging.DEBUG",
    "odoo.Command.CLEAR",
    "odoo.Command.CREATE",
    "odoo.Command.DELETE",
    "odoo.Command.LINK",
    "odoo.Command.SET",
    "odoo.Command.UNLINK",
    "odoo.Command.UPDATE",
    "odoo.Domain.FALSE",
    "odoo.Domain.NEGATIVE_OPERATORS",
    "odoo.Domain.TRUE",
    "pytz.utc",
    "re.DOTALL",
    "re.I",
    "re.IGNORECASE",
    "re.S",
    "re.VERBOSE",
    "re.X",
    "xmlrpc.client.MAXINT",
];

/// The value of one of [`CONSTANTS`].
pub fn constant(name: &str) -> R {
    let command = match name.strip_prefix("odoo.Command.") {
        Some("CREATE") => Some(0),
        Some("UPDATE") => Some(1),
        Some("DELETE") => Some(2),
        Some("UNLINK") => Some(3),
        Some("LINK") => Some(4),
        Some("CLEAR") => Some(5),
        Some("SET") => Some(6),
        _ => None,
    };
    if let Some(number) = command {
        return Ok(Value::Int(number));
    }
    if let Some(domain) = crate::domain::constant(name)? {
        return Ok(domain);
    }
    match name {
        "None" => return Ok(Value::None),
        "re.I" | "re.IGNORECASE" => return Ok(Value::Int(crate::regex::IGNORECASE)),
        "re.X" | "re.VERBOSE" => return Ok(Value::Int(crate::regex::VERBOSE)),
        "logging.DEBUG" => return Ok(Value::Int(10)),
        "xmlrpc.client.MAXINT" => return Ok(Value::Int(2_147_483_647)),
        // A zone is known by its name.
        "datetime.timezone.utc" | "pytz.utc" => return Ok(Value::str("UTC")),
        "re.S" | "re.DOTALL" => return Ok(Value::Int(crate::regex::DOTALL)),
        _ => {}
    }
    if name == "NotImplemented" {
        return Ok(Value::Builtin("NotImplemented"));
    }
    // The first moment that there is.
    if name == "datetime.datetime.min"
        && let Some(first) = crate::date::constant("datetime.date.min")
    {
        return Ok(Value::DateTime(Rc::new(crate::date::DateTime::new(
            first, [0; 4],
        )?)));
    }
    crate::date::constant(name)
        .map(Value::Date)
        .ok_or_else(|| Exc::not_lowered(name))
}

/// `iter(value)`, where the value may be an enumeration.
pub fn iterate(ctx: &Ctx, value: &Value) -> R<Iter> {
    match value {
        Value::Class(class) => Ok(Iter::Fixed(crate::class::items(ctx, class)?.into_iter())),
        value => iter(value),
    }
}

fn items(value: &Value) -> R<Vec<Value>> {
    iter(value)?.collect()
}

fn float_arg(value: &Value) -> R<f64> {
    match value {
        Value::Float(f) => Ok(*f),
        Value::Int(i) => Ok(ops::float(*i)),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        Value::Instance(i) if let Some(real) = i.real => Ok(real),
        other => Err(Exc::type_error(format!(
            "must be real number, not {}",
            other.type_name()
        ))),
    }
}

/// A float that is integral, as an integer.
fn to_int(f: f64) -> R {
    if f.is_nan() {
        return Err(Exc::new(
            "ValueError",
            "cannot convert float NaN to integer",
        ));
    }
    // 2**63 is exactly representable; anything below it in magnitude fits.
    if f.abs() < 9_223_372_036_854_775_808.0 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "in range, and the fraction is meant to go"
        )]
        return Ok(Value::Int(f as i64));
    }
    if f.is_infinite() {
        return Err(Exc::new(
            "OverflowError",
            "cannot convert float infinity to integer",
        ));
    }
    Err(Exc::not_lowered("an integer beyond 64 bits"))
}

/// Stable sort by `key`, in Python's `<`.
pub(crate) fn sort(ctx: &Ctx, items: Vec<Value>, key: &Value, reverse: bool) -> R<Vec<Value>> {
    let mut keyed = Vec::with_capacity(items.len());
    for item in items {
        let k = if key.is_none() {
            item.clone()
        } else {
            call_value(ctx, key, Args::new().pos(item.clone()))?
        };
        keyed.push((k, item));
    }
    if keyed.len() < 64 && ctx.python_minor <= 12 {
        return short_sort(keyed, reverse);
    }
    // Equal keys keep their order, also in reverse.
    let before = |a: &Value, b: &Value| -> R<bool> {
        let (a, b) = if reverse { (b, a) } else { (a, b) };
        match ops::compare(a, b)? {
            Some(order) => Ok(order == Ordering::Less),
            // Where a NaN ends up is a matter of CPython's sort algorithm.
            None => Err(Exc::not_lowered("sorting values without an order")),
        }
    };
    Ok(merge_sort(keyed, &before)?
        .into_iter()
        .map(|(_, item)| item)
        .collect())
}

/// `CPython`'s sort of fewer than 64 items, up to 3.12, comparison by comparison:
/// the run at the start, then a binary insertion of each item after it. Where
/// some keys have no order, such as sets or NaN, that decides the result.
fn short_sort(mut items: Vec<(Value, Value)>, reverse: bool) -> R<Vec<Value>> {
    let less = |a: &(Value, Value), b: &(Value, Value)| ops::lt(&a.0, &b.0);
    if reverse {
        items.reverse();
    }
    if items.len() > 1 {
        let descending = less(&items[1], &items[0])?;
        let mut run = 2;
        while run < items.len() && less(&items[run], &items[run - 1])? == descending {
            run += 1;
        }
        if descending {
            items[..run].reverse();
        }
        for at in run..items.len() {
            let (mut low, mut high) = (0, at);
            while low < high {
                let middle = low.midpoint(high);
                if less(&items[at], &items[middle])? {
                    high = middle;
                } else {
                    low = middle + 1;
                }
            }
            items[low..=at].rotate_right(1);
        }
    }
    if reverse {
        items.reverse();
    }
    Ok(items.into_iter().map(|(_, item)| item).collect())
}

/// A stable sort whose comparison may fail, which ends it.
fn merge_sort(
    mut items: Vec<(Value, Value)>,
    before: &dyn Fn(&Value, &Value) -> R<bool>,
) -> R<Vec<(Value, Value)>> {
    if items.len() < 2 {
        return Ok(items);
    }
    let right = merge_sort(items.split_off(items.len() / 2), before)?;
    let left = merge_sort(items, before)?;
    let mut out = Vec::with_capacity(left.len() + right.len());
    let (mut left, mut right) = (left.into_iter().peekable(), right.into_iter().peekable());
    while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
        let next = if before(&b.0, &a.0)? {
            right.next()
        } else {
            left.next()
        };
        out.extend(next);
    }
    out.extend(left);
    out.extend(right);
    Ok(out)
}

/// `sum(items, start)`. From Python 3.12 on, a run of floats is added with
/// Neumaier's compensation.
fn sum(ctx: &Ctx, values: &Value, start: Value) -> R {
    let mut it = iter(values)?;
    let mut total = start;
    loop {
        let Value::Float(mut acc) = total else {
            let Some(item) = it.next()? else {
                return Ok(total);
            };
            total = ops::binary(Op::Add, &total, &item)?;
            continue;
        };
        let mut c = 0.0_f64;
        loop {
            let settled = |acc: f64| {
                if c != 0.0 && c.is_finite() {
                    acc + c
                } else {
                    acc
                }
            };
            match it.next()? {
                Some(Value::Float(x)) if ctx.python_minor >= 12 => {
                    let t = acc + x;
                    if acc.abs() >= x.abs() {
                        c += (acc - t) + x;
                    } else {
                        c += (x - t) + acc;
                    }
                    acc = t;
                }
                Some(Value::Float(x)) => acc += x,
                Some(Value::Int(i)) => acc += ops::float(i),
                Some(other) => {
                    total = ops::binary(Op::Add, &Value::Float(settled(acc)), &other)?;
                    break;
                }
                None => return Ok(Value::Float(settled(acc))),
            }
        }
    }
}

/// A text of an address as it was before it was quoted: `%41` is a byte, and
/// what is no byte after a `%` stays as it stands.
fn unquoted(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        let digit = |at: usize| after.get(at).and_then(|c| char::from(*c).to_digit(16));
        if let (b'%', Some(high), Some(low)) = (first, digit(0), digit(1)) {
            bytes.extend(u8::try_from(high * 16 + low));
            rest = &after[2..];
        } else {
            bytes.push(*first);
            rest = after;
        }
    }
    bytes
}

/// A text as it stands in a query: a blank is a `+`.
fn quote_plus(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for byte in bytes {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(char::from(*byte));
            }
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// `urllib.parse.urlsplit(url)`: scheme, host, path, query and fragment.
fn split_url(url: &str) -> R<[String; 5]> {
    let url = url.trim_start_matches(|c| c <= ' ');
    let url = url.replace(['\t', '\r', '\n'], "");
    let (mut scheme, mut host, mut rest) = (String::new(), "", &*url);
    if let Some((before, after)) = url.split_once(':')
        && before.starts_with(|c: char| c.is_ascii_alphabetic())
        && before
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        (scheme, rest) = (before.to_ascii_lowercase(), after);
    }
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        (host, rest) = after.split_at(end);
        // Python looks at the address in the brackets, and at what the letters
        // of another alphabet stand for.
        if host.contains(['[', ']']) || !host.is_ascii() {
            return Err(Exc::not_lowered(format!("the host {host:?}")));
        }
    }
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    Ok([&*scheme, host, path, query, fragment].map(ToOwned::to_owned))
}

/// The schemes after which `urlunsplit` writes `//` also without a host.
const WITH_HOST: &[&str] = &[
    "ftp",
    "http",
    "gopher",
    "nntp",
    "telnet",
    "imap",
    "wais",
    "file",
    "mms",
    "https",
    "shttp",
    "snews",
    "prospero",
    "rtsp",
    "rtsps",
    "rtspu",
    "rsync",
    "svn",
    "svn+ssh",
    "sftp",
    "nfs",
    "git",
    "git+ssh",
    "ws",
    "wss",
    "itms-services",
];

/// `urllib.parse.urlunsplit(parts)`.
fn join_url([scheme, host, path, query, fragment]: [&str; 5]) -> String {
    let mut url = String::new();
    if !scheme.is_empty() {
        url.push_str(scheme);
        url.push(':');
    }
    if !host.is_empty() || WITH_HOST.contains(&scheme) && !path.starts_with("//") {
        url.push_str("//");
        url.push_str(host);
        if !path.is_empty() && !path.starts_with('/') {
            url.push('/');
        }
    }
    url.push_str(path);
    for (mark, part) in [('?', query), ('#', fragment)] {
        if !part.is_empty() {
            url.push(mark);
            url.push_str(part);
        }
    }
    url
}

/// Base64 with the letters that may stand in an address.
fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let at = |i: usize| three.get(i).copied().map_or(0, u32::from);
        let all = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            // So many letters as the bytes fill.
            out.push(if i <= three.len() {
                char::from(LETTERS[(all >> (18 - 6 * i)) as usize & 63])
            } else {
                '='
            });
        }
    }
    out
}

fn round(value: &Value, digits: &Value) -> R {
    match (value, digits) {
        (Value::Instance(i), _) if let Some(real) = i.real => round(&Value::Float(real), digits),
        (Value::Int(_) | Value::Bool(_), Value::None) => {
            ops::binary(Op::Add, value, &Value::Int(0))
        }
        (Value::Int(i), Value::Int(n)) if *n >= 0 => Ok(Value::Int(*i)),
        (Value::Float(f), Value::None) => to_int(f.round_ties_even()),
        (Value::Float(f), Value::Int(n)) if *n >= 0 => {
            if !f.is_finite() {
                return Ok(value.clone());
            }
            let n = usize::try_from(*n).unwrap_or(usize::MAX).min(400);
            format!("{f:.n$}")
                .parse()
                .map(Value::Float)
                .map_err(|_| Exc::new("ValueError", "round"))
        }
        _ => Err(Exc::not_lowered(format!(
            "round({}, {})",
            value.type_name(),
            crate::format::repr(digits)
        ))),
    }
}

fn is_instance(ctx: &Ctx, value: &Value, class: &Value) -> R<bool> {
    match class {
        Value::Class(class) => match (class.name, value) {
            // Whatever can be asked for its items is one.
            ("collections.abc.Iterable", Value::Instance(_)) => {
                crate::class::offers(value, "__iter__")
            }
            ("collections.abc.Sized", Value::Instance(_)) => crate::class::offers(value, "__len__"),
            ("collections.abc.Sized", value) if len(value).is_ok() => Ok(true),
            (_, Value::Instance(i)) => Ok(i.class.derives_from(class.name)),
            (_, Value::Field(field)) => {
                let of = crate::class::of_field(ctx, field)?;
                Ok(of.is_some_and(|of| of.derives_from(class.name)))
            }
            // Those that Python registers there.
            ("collections.abc.Set", value) => Ok(matches!(
                value,
                Value::Set(_) | Value::FrozenSet(_) | Value::View(_, Part::Keys | Part::Items)
            )),
            ("collections.abc.Mapping", value) => {
                Ok(matches!(value, Value::Dict(_) | Value::FrozenDict(_)))
            }
            ("collections.abc.Iterable", value) if crate::iter::is_iterable(value) => Ok(true),
            ("collections.abc.Sized", Value::Iter(_) | Value::Builtin(_)) => Ok(false),
            (
                "collections.abc.Iterable" | "collections.abc.Sized",
                Value::None
                | Value::Bool(_)
                | Value::Int(_)
                | Value::Float(_)
                | Value::Date(_)
                | Value::DateTime(_)
                | Value::Func(_),
            ) => Ok(false),
            (name, _) if name.starts_with("collections.abc.") => {
                Err(Exc::not_lowered(format!("isinstance(_, {name})")))
            }
            _ => Ok(false),
        },
        Value::ErrorClass(kinds) => {
            Ok(matches!(value, Value::Error(e) if kinds.contains(&&*e.kind)))
        }
        // The class of a model: its records, and those of what derives from it.
        Value::Model(of) => match value {
            Value::Records(records) => ctx.host.model_derives(&records.model, of),
            _ => Ok(false),
        },
        Value::Builtin("tuple") if matches!(value, Value::Instance(_)) => {
            Ok(crate::class::as_tuple(value)?.is_some())
        }
        // A member of an `IntEnum` is one.
        Value::Builtin("int") if matches!(value, Value::Instance(i) if i.number.is_some()) => {
            Ok(true)
        }
        Value::Builtin("float") if matches!(value, Value::Instance(i) if i.real.is_some()) => {
            Ok(true)
        }
        Value::Tuple(classes) => {
            for class in classes.iter() {
                if is_instance(ctx, value, class)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Value::Builtin(name) => Ok(match (*name, value) {
            ("odoo.Model", Value::Records(_))
            | ("int", Value::Bool(_))
            | ("dict", Value::FrozenDict(_))
            | ("datetime.date", Value::DateTime(_))
            | ("str", Value::Markup(_))
            | ("object", _) => true,
            ("markupsafe.Markup", v) => matches!(v, Value::Markup(_)),
            ("dateutil.relativedelta.relativedelta", v) => matches!(v, Value::Delta(_)),
            ("odoo.SQL", v) => matches!(v, Value::Sql(_)),
            ("odoo.Domain", v) => matches!(v, Value::Domain(_)),
            ("odoo.Environment", v) => matches!(v, Value::Env(_)),
            ("contextlib.ExitStack", v) => matches!(v, Value::ExitStack(_)),
            ("contextlib.nullcontext", v) => {
                matches!(v, Value::Manager(m) if matches!(**m, crate::context::Manager::Null(_)))
            }
            ("contextlib.suppress", v) => {
                matches!(v, Value::Manager(m) if matches!(**m, crate::context::Manager::Suppress(_)))
            }
            ("odoo.tools.misc.StackMap", v) => matches!(v, Value::StackMap(_)),
            // It is kept as a plain dictionary, so the two cannot be told apart.
            ("collections.OrderedDict", Value::Dict(_)) => {
                return Err(Exc::not_lowered("isinstance(_, OrderedDict)"));
            }
            // A queue is kept as a list, so the two cannot be told apart.
            ("collections.deque", Value::List(_)) => {
                return Err(Exc::not_lowered("isinstance(_, deque)"));
            }
            ("odoo.frozendict", v) => v.type_name() == "frozendict",
            ("collections.defaultdict" | "collections.Counter", Value::Dict(d)) => {
                let counter = matches!(
                    d.borrow().factory,
                    Some(Value::Builtin("collections.Counter"))
                );
                d.borrow().factory.is_some() && counter == (*name == "collections.Counter")
            }
            (name, v) => name == v.type_name(),
        }),
        other => Err(Exc::not_lowered(format!(
            "isinstance(_, {})",
            other.type_name()
        ))),
    }
}

/// A copy down to what cannot change. `made` are the lists and dictionaries
/// copied already, by address: one that is there twice stays one.
fn copied(value: &Value, made: &mut Vec<(usize, Value)>) -> R {
    let address = match value {
        Value::List(l) => Rc::as_ptr(l) as usize,
        Value::Dict(d) => Rc::as_ptr(d) as usize,
        Value::Tuple(t) => {
            let address = Rc::as_ptr(t).cast::<Value>() as usize;
            let known = |made: &[(usize, Value)]| {
                let known = made.iter().find(|(known, _)| *known == address);
                known.map(|(_, copy)| copy.clone())
            };
            if let (Some(copy), false) = (known(made), t.is_empty()) {
                return Ok(copy);
            }
            let items: Vec<Value> = t.iter().map(|i| copied(i, made)).collect::<R<_>>()?;
            // It may be in one of its own items.
            if let (Some(copy), false) = (known(made), t.is_empty()) {
                return Ok(copy);
            }
            // One in which nothing can change is its own copy.
            let same = t.iter().zip(&items).all(|(a, b)| match a {
                Value::List(_) | Value::Dict(_) => false,
                Value::Tuple(_) => ops::is(a, b),
                _ => true,
            });
            let copy = if same {
                value.clone()
            } else {
                Value::tuple(items)
            };
            made.push((address, copy.clone()));
            return Ok(copy);
        }
        Value::None
        | Value::Bool(_)
        | Value::Int(_)
        | Value::Float(_)
        | Value::Str(_)
        | Value::Bytes(_)
        | Value::Date(_)
        | Value::DateTime(_)
        | Value::Span(_)
        | Value::Func(_)
        | Value::Class(_)
        | Value::Builtin(_) => return Ok(value.clone()),
        other => {
            return Err(Exc::not_lowered(format!(
                "a deep copy of a {}",
                other.type_name()
            )));
        }
    };
    if let Some((_, known)) = made.iter().find(|(known, _)| *known == address) {
        return Ok(known.clone());
    }
    Ok(match value {
        Value::List(l) => {
            let out = Value::list(Vec::new());
            made.push((address, out.clone()));
            for item in l.borrow().iter() {
                let item = copied(item, made)?;
                if let Value::List(out) = &out {
                    out.borrow_mut().push(item);
                }
            }
            out
        }
        Value::Dict(d) => {
            let factory = d.borrow().factory.clone();
            let out = Rc::new(RefCell::new(Dict {
                factory,
                ..Dict::default()
            }));
            made.push((address, Value::Dict(Rc::clone(&out))));
            for (key, item) in &d.borrow().map {
                let (key, item) = (copied(&key.0, made)?, copied(item, made)?);
                out.borrow_mut().insert(key, item)?;
            }
            Value::Dict(out)
        }
        other => other.clone(),
    })
}

fn dict_from(source: Option<Value>, kwargs: &Value) -> R<Dict> {
    let mut dict = Dict::default();
    match source {
        None => {}
        Some(v @ (Value::Dict(_) | Value::FrozenDict(_))) => ops::update(&mut dict, &v)?,
        Some(mapping) if let Some(keys) = crate::class::special(&mapping, "keys", &[])? => {
            for key in items(&keys)? {
                let value = crate::class::special(&mapping, "__getitem__", &[&key])?;
                let value = value.ok_or_else(|| ops::no_attribute(&mapping, "__getitem__"))?;
                dict.insert(key, value)?;
            }
        }
        Some(pairs) => {
            for pair in items(&pairs)? {
                let mut pair = ops::unpack(&pair, 2)?;
                if let (Some(k), Some(v)) = (pair.next(), pair.next()) {
                    dict.insert(k, v)?;
                }
            }
        }
    }
    ops::update(&mut dict, kwargs)?;
    Ok(dict)
}

fn extreme(ctx: &Ctx, name: &'static str, args: Args) -> R {
    let mut p = Params::new(name, args);
    let key = p.keyword_only("key").unwrap_or(Value::None);
    let default = p.keyword_only("default");
    let Value::Tuple(pos) = p.varargs() else {
        return Err(Exc::type_error(name));
    };
    p.finish()?;
    let values = match &*pos {
        [one] => items(one)?,
        many => many.to_vec(),
    };
    let mut best: Option<(Value, Value)> = None;
    for value in values {
        let k = if key.is_none() {
            value.clone()
        } else {
            call_value(ctx, &key, Args::new().pos(value.clone()))?
        };
        let better = match &best {
            None => true,
            Some((b, _)) if name == "max" => ops::lt(b, &k)?,
            Some((b, _)) => ops::lt(&k, b)?,
        };
        if better {
            best = Some((k, value));
        }
    }
    best.map(|(_, v)| v)
        .or(default)
        .ok_or_else(|| Exc::new("ValueError", format!("{name}() iterable argument is empty")))
}

/// The digits of a number in a string, without the underscores Python allows
/// between two of them.
fn number_text(s: &str) -> Option<String> {
    let bytes = s.trim().as_bytes();
    let digit = |at: Option<usize>| {
        at.and_then(|at| bytes.get(at))
            .is_some_and(u8::is_ascii_digit)
    };
    let placed = bytes
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'_')
        .all(|(i, _)| digit(i.checked_sub(1)) && digit(Some(i + 1)));
    placed.then(|| s.trim().replace('_', ""))
}

/// The zero of each other script's decimal digits, in Unicode 15.0.0; the others
/// follow it.
const ZEROS: &[char] = &[
    '\u{660}',
    '\u{6f0}',
    '\u{7c0}',
    '\u{966}',
    '\u{9e6}',
    '\u{a66}',
    '\u{ae6}',
    '\u{b66}',
    '\u{be6}',
    '\u{c66}',
    '\u{ce6}',
    '\u{d66}',
    '\u{de6}',
    '\u{e50}',
    '\u{ed0}',
    '\u{f20}',
    '\u{1040}',
    '\u{1090}',
    '\u{17e0}',
    '\u{1810}',
    '\u{1946}',
    '\u{19d0}',
    '\u{1a80}',
    '\u{1a90}',
    '\u{1b50}',
    '\u{1bb0}',
    '\u{1c40}',
    '\u{1c50}',
    '\u{a620}',
    '\u{a8d0}',
    '\u{a900}',
    '\u{a9d0}',
    '\u{a9f0}',
    '\u{aa50}',
    '\u{abf0}',
    '\u{ff10}',
    '\u{104a0}',
    '\u{10d30}',
    '\u{11066}',
    '\u{110f0}',
    '\u{11136}',
    '\u{111d0}',
    '\u{112f0}',
    '\u{11450}',
    '\u{114d0}',
    '\u{11650}',
    '\u{116c0}',
    '\u{11730}',
    '\u{118e0}',
    '\u{11950}',
    '\u{11c50}',
    '\u{11d50}',
    '\u{11da0}',
    '\u{11f50}',
    '\u{16a60}',
    '\u{16ac0}',
    '\u{16b50}',
    '\u{1d7ce}',
    '\u{1d7d8}',
    '\u{1d7e2}',
    '\u{1d7ec}',
    '\u{1d7f6}',
    '\u{1e140}',
    '\u{1e2f0}',
    '\u{1e4f0}',
    '\u{1e950}',
    '\u{1fbf0}',
];

/// A text with ASCII digits in place of any others.
fn ascii_digits(s: &str) -> std::borrow::Cow<'_, str> {
    if s.is_ascii() {
        return s.into();
    }
    let digit = |c: char| {
        let zero = ZEROS[..ZEROS.partition_point(|zero| *zero <= c)].last()?;
        char::from_digit(u32::from(c) - u32::from(*zero), 10)
    };
    s.chars().map(|c| digit(c).unwrap_or(c)).collect()
}

fn parse_int(s: &str) -> R {
    let parsed = number_text(&ascii_digits(s)).map(|text| text.parse());
    match parsed {
        Some(Ok(i)) => Ok(Value::Int(i)),
        Some(Err(e))
            if matches!(
                e.kind(),
                IntErrorKind::PosOverflow | IntErrorKind::NegOverflow
            ) =>
        {
            Err(Exc::not_lowered("an integer beyond 64 bits"))
        }
        _ => Err(Exc::new(
            "ValueError",
            format!(
                "invalid literal for int() with base 10: {}",
                crate::format::repr(&Value::str(s))
            ),
        )),
    }
}

/// The same with digits of another base.
fn parse_int_of_base(s: &str, base: &Value) -> R {
    let radix = match base {
        Value::Int(10) => return parse_int(s),
        Value::Int(base @ 2..=36) => u32::try_from(*base).unwrap_or_default(),
        Value::Int(0) => return Err(Exc::not_lowered("int() of a number that says its base")),
        Value::Int(_) => {
            let why = "int() base must be >= 2 and <= 36, or 0";
            return Err(Exc::new("ValueError", why));
        }
        _ => return Err(Exc::not_lowered("int() with a base that is no integer")),
    };
    let digits = ascii_digits(s);
    let text = digits.trim();
    let prefix = text.trim_start_matches(['+', '-']).get(..2);
    let has_prefix = matches!(
        (radix, prefix),
        (2, Some("0b" | "0B")) | (8, Some("0o" | "0O")) | (16, Some("0x" | "0X"))
    );
    if has_prefix || text.contains('_') {
        return Err(Exc::not_lowered(
            "int() of digits with a prefix or a line between them",
        ));
    }
    match i64::from_str_radix(text, radix) {
        Ok(number) => Ok(Value::Int(number)),
        Err(e)
            if matches!(
                e.kind(),
                IntErrorKind::PosOverflow | IntErrorKind::NegOverflow
            ) =>
        {
            Err(Exc::not_lowered("an integer beyond 64 bits"))
        }
        Err(_) => Err(Exc::new(
            "ValueError",
            format!(
                "invalid literal for int() with base {radix}: {}",
                crate::format::repr(&Value::str(s))
            ),
        )),
    }
}

/// `int(x)`.
fn int(x: Option<Value>) -> R {
    Ok(match x {
        None => Value::Int(0),
        Some(Value::Float(f)) => to_int(f.trunc())?,
        Some(Value::Str(s)) => parse_int(&s)?,
        Some(v @ (Value::Int(_) | Value::Bool(_))) => ops::binary(Op::Add, &v, &Value::Int(0))?,
        Some(Value::Instance(i)) if let Some(n) = i.number => Value::Int(n),
        Some(Value::Instance(i)) if let Some(real) = i.real => to_int(real.trunc())?,
        Some(v) => {
            return Err(Exc::type_error(format!(
                "int() argument must be a number, not '{}'",
                v.type_name()
            )));
        }
    })
}

fn parse_float(s: &str) -> R {
    number_text(s)
        .and_then(|text| text.parse().ok())
        .map(Value::Float)
        .ok_or_else(|| {
            Exc::new(
                "ValueError",
                format!(
                    "could not convert string to float: {}",
                    crate::format::repr(&Value::str(s))
                ),
            )
        })
}

/// `name(...)`.
pub fn call(ctx: &Ctx, name: &'static str, args: Args) -> R {
    crate::call::settled(answer(ctx, name, args))
}

fn answer(ctx: &Ctx, name: &'static str, args: Args) -> R {
    if matches!(name, "max" | "min") {
        return extreme(ctx, name, args);
    }
    // As a value, which nobody says the module of.
    if name == "odoo.translate" {
        return crate::translate::told(ctx, "", args, [const { Value::Unbound }; 3]);
    }
    if matches!(name, "filter" | "map" | "eval") && !args.kw.is_empty() {
        return Err(Exc::type_error(format!(
            "{name}() takes no keyword arguments"
        )));
    }
    let mut args = args;
    if matches!(
        name,
        "list" | "tuple" | "set" | "frozenset" | "sorted" | "len" | "enumerate"
    ) && let Some(first) = args.pos.first_mut()
        && let Value::Class(class) = first
    {
        *first = Value::list(crate::class::items(ctx, class)?);
    }
    if name == PARTIAL {
        return partial(ctx, args);
    }
    let mut p = Params::new(name, args);
    let out = match name {
        "abs" => match p.required("x")? {
            Value::Float(f) => Value::Float(f.abs()),
            v if ops::lt(&v, &Value::Int(0))? => ops::neg(&v)?,
            v => ops::binary(Op::Add, &v, &Value::Int(0))?,
        },
        "all" | "any" => {
            let mut it = iter(&p.required("iterable")?)?;
            let wanted = name == "any";
            let mut found = !wanted;
            while let Some(v) = it.next()? {
                if v.truthy() == wanted {
                    found = wanted;
                    break;
                }
            }
            Value::Bool(found)
        }
        "bytes" => {
            let source = p.optional("source")?;
            let how = (p.optional("encoding")?, p.optional("errors")?);
            // What the call is given is looked at before any of it is used.
            p.finish()?;
            return bytes(ctx, source, how);
        }
        "sys.getdefaultencoding" => Value::str("utf-8"),
        "bool" => Value::Bool(p.optional("x")?.is_some_and(|v| v.truthy())),
        "dict" | "collections.OrderedDict" => {
            let source = p.positional_only();
            Value::dict(dict_from(source, &p.kwargs()?)?)
        }
        "odoo.frozendict" => {
            let source = p.positional_only();
            Value::FrozenDict(Rc::new(dict_from(source, &p.kwargs()?)?))
        }
        "collections.defaultdict" => {
            let factory = p.positional_only();
            let source = p.positional_only();
            let mut dict = dict_from(source, &p.kwargs()?)?;
            dict.factory = factory.filter(|f| !f.is_none());
            Value::dict(dict)
        }
        "collections.Counter" => {
            let mut counts = Dict {
                factory: Some(Value::Builtin("collections.Counter")),
                ..Dict::default()
            };
            match p.optional("iterable")? {
                None => {}
                Some(Value::Dict(_) | Value::FrozenDict(_)) => {
                    return Err(Exc::not_lowered("Counter() of a mapping"));
                }
                Some(values) => {
                    for value in items(&values)? {
                        let count = counts.get(&value).cloned().unwrap_or(Value::Int(0));
                        counts.insert(value, ops::binary(Op::Add, &count, &Value::Int(1))?)?;
                    }
                }
            }
            Value::dict(counts)
        }
        "dict.fromkeys" => {
            let keys = p.required("iterable")?;
            let value = p.optional("value")?.unwrap_or(Value::None);
            let mut dict = Dict::default();
            for key in items(&keys)? {
                dict.insert(key, value.clone())?;
            }
            Value::dict(dict)
        }
        "ord" => {
            let one = p
                .positional_only()
                .ok_or_else(|| Exc::type_error("ord() takes exactly one argument (0 given)"))?;
            let (at, length) = match &one {
                Value::Str(text) | Value::Markup(text) => {
                    (text.chars().next().map(u32::from), text.chars().count())
                }
                Value::Bytes(bytes) => (bytes.first().map(|b| u32::from(*b)), bytes.len()),
                _ => {
                    return Err(Exc::type_error(format!(
                        "ord() expected string of length 1, but {} found",
                        one.type_name()
                    )));
                }
            };
            match at {
                Some(at) if length == 1 => Value::Int(i64::from(at)),
                _ => {
                    return Err(Exc::type_error(format!(
                        "ord() expected a character, but string of length {length} found"
                    )));
                }
            }
        }
        "divmod" => {
            let (a, b) = (p.required("x")?, p.required("y")?);
            // Another class has `__divmod__` for it, which nothing here asks for.
            let of_python =
                |v: &Value| matches!(v, Value::Int(_) | Value::Bool(_) | Value::Float(_));
            if !of_python(&a) || !of_python(&b) {
                return Err(Exc::not_lowered(
                    "divmod() of what is no number of Python's",
                ));
            }
            Value::tuple(vec![
                ops::binary(Op::FloorDiv, &a, &b)?,
                ops::binary(Op::Mod, &a, &b)?,
            ])
        }
        "enumerate" => {
            let inner = iter(&p.required("iterable")?)?;
            let start = match p.optional("start")? {
                None => 0,
                Some(Value::Int(i)) => i,
                Some(_) => return Err(Exc::type_error("enumerate() start must be an integer")),
            };
            Iter::Enumerate(Box::new(inner), Some(start)).into_value()
        }
        "filter" => {
            let f = p.required("function")?;
            let items = iter(&p.required("iterable")?)?.into_shared();
            let ctx = ctx.clone();
            Iter::Filter { ctx, f, items }.into_value()
        }
        "float" => match p.optional("x")? {
            None => Value::Float(0.0),
            Some(Value::Str(s)) => parse_float(&s)?,
            Some(v) => Value::Float(float_arg(&v)?),
        },
        "getattr" => {
            let (value, attr) = (p.required("object")?, p.required("name")?);
            let default = p.optional("default")?;
            match (get_named(ctx, &value, &attr), default) {
                (Err(e), Some(default)) if &*e.kind == "AttributeError" => default,
                (result, _) => result?,
            }
        }
        "hasattr" => {
            let (value, attr) = (p.required("object")?, p.required("name")?);
            match get_named(ctx, &value, &attr) {
                Err(e) if &*e.kind == "AttributeError" => Value::Bool(false),
                result => {
                    result?;
                    Value::Bool(true)
                }
            }
        }
        "int" => match (p.optional("x")?, p.optional("base")?) {
            (Some(Value::Str(s)), Some(base)) => parse_int_of_base(&s, &base)?,
            (_, Some(_)) => {
                let why = "int() can't convert non-string with explicit base";
                return Err(Exc::type_error(why));
            }
            (x, None) => int(x)?,
        },
        "isinstance" => {
            let (value, class) = (p.required("obj")?, p.required("class")?);
            Value::Bool(is_instance(ctx, &value, &class)?)
        }
        "issubclass" => match (p.required("cls")?, p.required("class_or_tuple")?) {
            (Value::Model(model), Value::Model(of)) => {
                Value::Bool(ctx.host.model_derives(&model, &of)?)
            }
            _ => return Err(Exc::not_lowered("issubclass() of what is no model")),
        },
        "callable" => Value::Bool(match p.required("obj")? {
            Value::Func(_) | Value::Class(_) | Value::ErrorClass(_) | Value::Env(_) => true,
            Value::Builtin(name) => name != "NotImplemented" && !name.starts_with("datetime.time."),
            of => crate::class::offers(&of, "__call__")?,
        }),
        "operator.add" | "operator.and_" | "operator.mul" | "operator.or_" | "operator.sub" => {
            let op = match name {
                "operator.add" => Op::Add,
                "operator.and_" => Op::BitAnd,
                "operator.mul" => Op::Mul,
                "operator.or_" => Op::BitOr,
                _ => Op::Sub,
            };
            ops::binary(op, &p.required("a")?, &p.required("b")?)?
        }
        "operator.eq" | "operator.ge" | "operator.gt" | "operator.is_" | "operator.is_not"
        | "operator.le" | "operator.lt" | "operator.ne" => {
            let (a, b) = (p.required("a")?, p.required("b")?);
            Value::Bool(match name {
                "operator.eq" => ops::eq(&a, &b)?,
                "operator.ge" => ops::ge(&a, &b)?,
                "operator.gt" => ops::gt(&a, &b)?,
                "operator.is_" => ops::is(&a, &b),
                "operator.is_not" => !ops::is(&a, &b),
                "operator.le" => ops::le(&a, &b)?,
                "operator.lt" => ops::lt(&a, &b)?,
                _ => !ops::eq(&a, &b)?,
            })
        }
        "copy.copy" => match p.required("x")? {
            Value::List(l) => Value::list(l.borrow().clone()),
            Value::Dict(d) => Value::dict(d.borrow().clone()),
            // What cannot change is its own copy, and what is in it stays.
            same @ Value::Tuple(_) => same,
            other => copied(&other, &mut Vec::new())
                .map_err(|_| Exc::not_lowered(format!("a copy of a {}", other.type_name())))?,
        },
        "copy.deepcopy" => copied(&p.required("x")?, &mut Vec::new())?,
        "hash" => Value::Int(crate::value::hash_number(&p.required("obj")?)?),
        "id" => {
            // Only of what is one object here as well: a number or a text that
            // Python has once can be here several times.
            let at = match p.required("obj")? {
                Value::Instance(of) => Rc::as_ptr(&of).addr(),
                Value::List(of) => Rc::as_ptr(&of).addr(),
                Value::Dict(of) => Rc::as_ptr(&of).addr(),
                Value::Set(of) => Rc::as_ptr(&of).addr(),
                Value::Object(of) => Rc::as_ptr(&of).addr(),
                other => {
                    let what = other.type_name();
                    return Err(Exc::not_lowered(format!("id() of {what}")));
                }
            };
            Value::Int(at.cast_signed() as i64)
        }
        "float.__new__" => {
            let class = p.required("cls")?;
            let number = match p.optional("x")? {
                None => 0.0,
                Some(Value::Str(s)) => float_arg(&parse_float(&s)?)?,
                Some(v) => float_arg(&v)?,
            };
            crate::class::new_float(ctx, &class, number)?
        }
        "object.__new__" => crate::class::new(ctx, &p.required("cls")?)?,
        "object.__setattr__" => {
            let (of, name) = (p.required("self")?, p.required("name")?);
            let Value::Str(name) = name else {
                return Err(Exc::type_error("attribute name must be string"));
            };
            crate::class::set_plainly(ctx, &of, &name, p.required("value")?)?;
            Value::None
        }
        "type" => ops::class_of(&p.required("object")?)?,
        // As the dictionary is now: it does not follow a later change of it.
        "types.MappingProxyType" => match p.required("mapping")? {
            Value::Dict(d) => Value::FrozenDict(Rc::new(d.borrow().clone())),
            other => {
                return Err(Exc::not_lowered(format!(
                    "a proxy of a {}",
                    other.type_name()
                )));
            }
        },
        // Nobody listens.
        "warnings.warn" => {
            p.varargs();
            p.kwargs()?;
            Value::None
        }
        "functools.reduce" => {
            let f = p.required("function")?;
            let mut items = iter(&p.required("iterable")?)?;
            let mut out = match p.optional("initial")? {
                Some(first) => first,
                None => items.next()?.ok_or_else(|| {
                    Exc::type_error("reduce() of empty iterable with no initial value")
                })?,
            };
            while let Some(item) = items.next()? {
                out = call_value(ctx, &f, Args::new().pos(out).pos(item))?;
            }
            out
        }
        "itertools.chain" => {
            let outer = Box::new(iter(&p.varargs())?);
            Iter::Chain { outer, now: None }.into_value()
        }
        "itertools.chain.from_iterable" => {
            // It takes its iterable by position only.
            let Some(iterable) = p.positional_only() else {
                let what = "chain.from_iterable() takes exactly one argument (0 given)";
                return Err(Exc::type_error(what));
            };
            let outer = Box::new(iter(&iterable)?);
            Iter::Chain { outer, now: None }.into_value()
        }
        "itertools.islice" => {
            let items = iter(&p.required("iterable")?)?.into_shared();
            match (p.required("stop")?, p.optional("end")?) {
                (Value::Int(n), None) => match usize::try_from(n) {
                    Ok(n) => Iter::First(items, n).into_value(),
                    Err(_) => {
                        return Err(Exc::new(
                            "ValueError",
                            "Stop argument for islice() must be None or an integer: 0 <= x <= sys.maxsize.",
                        ));
                    }
                },
                _ => return Err(Exc::not_lowered("islice() with more than an end")),
            }
        }
        "itertools.tee" => {
            let items = iter(&p.required("iterable")?)?.into_shared();
            let n = match p.optional("n")? {
                None => 2,
                Some(Value::Int(n)) => {
                    usize::try_from(n).map_err(|_| Exc::new("ValueError", "n must be >= 0"))?
                }
                Some(_) => return Err(Exc::type_error("tee() takes a number")),
            };
            // One that already is a part goes on as another part.
            let part = match &*items.borrow() {
                Iter::Tee { items, at } => (Rc::clone(items), at.clone()),
                _ => (Rc::new(Pulled::new(Rc::clone(&items))), Later::default()),
            };
            let parts = (0..n).map(|_| {
                let (items, at) = part.clone();
                Iter::Tee { items, at }.into_value()
            });
            Value::tuple(parts.collect())
        }
        "itertools.starmap" => {
            let f = p.required("function")?;
            let items = iter(&p.required("iterable")?)?.into_shared();
            let f = crate::func("starmap", move |ctx, mut args: Args| {
                let given = args.pos.pop().unwrap_or(Value::None);
                call_value(ctx, &f, Args::new().star(&given)?)
            });
            let (ctx, parts) = (ctx.clone(), vec![items]);
            Iter::Map { ctx, f, parts }.into_value()
        }
        "binascii.crc32" => match (p.required("data")?, p.optional("crc")?) {
            (Value::Bytes(bytes), None) => Value::Int(i64::from(crc32fast::hash(&bytes))),
            (Value::Bytes(_), Some(_)) => return Err(Exc::not_lowered("crc32() that goes on")),
            (other, _) => {
                return Err(Exc::type_error(format!(
                    "a bytes-like object is required, not '{}'",
                    other.type_name()
                )));
            }
        },
        "itertools.count" => {
            let start = p.optional("start")?.unwrap_or(Value::Int(0));
            let step = p.optional("step")?.unwrap_or(Value::Int(1));
            let (Value::Int(start), Value::Int(step)) = (&start, &step) else {
                return Err(Exc::not_lowered("count() of what is no integer"));
            };
            Iter::Count(Some(*start), *step).into_value()
        }
        "itertools.repeat" => {
            let object = p.required("object")?;
            let Some(times) = p.optional("times")? else {
                p.finish()?;
                return Ok(Iter::Repeat(object, None).into_value());
            };
            let Value::Int(times) = times else {
                return Err(Exc::type_error("repeat() times must be an integer"));
            };
            Iter::Repeat(object, Some(times)).into_value()
        }
        "iter" => iterate(ctx, &p.required("iterable")?)?.into_value(),
        "len" => Value::Int(len(&p.required("obj")?)?),
        // A queue is a list that is also taken from at its start.
        "list" | "collections.deque" => Value::list(
            p.optional("iterable")?
                .map_or_else(|| Ok(Vec::new()), |v| items(&v))?,
        ),
        "tuple" => Value::tuple(
            p.optional("iterable")?
                .map_or_else(|| Ok(Vec::new()), |v| items(&v))?,
        ),
        "set" | "frozenset" => {
            let mut made = Set::default();
            match p.optional("iterable")? {
                // A frozen one is its own copy.
                Some(Value::FrozenSet(same)) if name == "frozenset" => {
                    p.finish()?;
                    return Ok(Value::FrozenSet(same));
                }
                Some(from) => made.take_in(crate::methods::source(&from)?),
                None => {}
            }
            if name == "set" {
                Value::set(made)
            } else {
                Value::FrozenSet(Rc::new(made))
            }
        }
        "math.floor" | "math.ceil" | "math.trunc" => match p.required("x")? {
            Value::Float(f) => to_int(match name {
                "math.floor" => f.floor(),
                "math.ceil" => f.ceil(),
                _ => f.trunc(),
            })?,
            v => ops::binary(Op::Add, &v, &Value::Int(0))?,
        },
        "math.log2" | "math.log10" | "math.sqrt" => {
            let x = float_arg(&p.required("x")?)?;
            if x < 0.0 || (x == 0.0 && name != "math.sqrt") {
                return Err(Exc::new("ValueError", "math domain error"));
            }
            Value::Float(match name {
                "math.log2" => x.log2(),
                "math.log10" => x.log10(),
                _ => x.sqrt(),
            })
        }
        "math.copysign" => {
            let (x, y) = (float_arg(&p.required("x")?)?, float_arg(&p.required("y")?)?);
            Value::Float(x.copysign(y))
        }
        "math.isclose" => {
            let (a, b) = (float_arg(&p.required("a")?)?, float_arg(&p.required("b")?)?);
            let rel = p
                .keyword_only("rel_tol")
                .map_or(Ok(1e-9), |v| float_arg(&v))?;
            let abs = p
                .keyword_only("abs_tol")
                .map_or(Ok(0.0), |v| float_arg(&v))?;
            #[expect(
                clippy::float_cmp,
                reason = "math.isclose begins with an exact comparison"
            )]
            let same = a == b;
            let diff = (b - a).abs();
            Value::Bool(
                same || (diff.is_finite()
                    && (diff <= (rel * b).abs() || diff <= (rel * a).abs() || diff <= abs)),
            )
        }
        "next" => {
            let it = p.required("iterator")?;
            let default = p.optional("default")?;
            let it = match it {
                Value::Instance(_) if crate::class::has(&it, "__next__")? => {
                    Iter::Object(it).into_value()
                }
                it => it,
            };
            let Value::Iter(it) = &it else {
                return Err(Exc::type_error(format!(
                    "'{}' object is not an iterator",
                    it.type_name()
                )));
            };
            // Not while it is borrowed: its function may ask it for more.
            let item = Iter::Shared(Rc::clone(it)).next()?;
            item.or(default)
                .ok_or_else(|| Exc::new("StopIteration", ""))?
        }
        "odoo.Command.create" => command(0, Value::Int(0), p.required("values")?),
        "odoo.Command.update" => command(1, p.required("id")?, p.required("values")?),
        "odoo.Command.delete" => command(2, p.required("id")?, Value::Int(0)),
        "odoo.Command.unlink" => command(3, p.required("id")?, Value::Int(0)),
        "odoo.Command.link" => command(4, p.required("id")?, Value::Int(0)),
        "odoo.Command.clear" => command(5, Value::Int(0), Value::Int(0)),
        "odoo.Command.set" => command(6, Value::Int(0), p.required("ids")?),
        "contextlib.ExitStack" => Value::ExitStack(crate::context::Stack::default()),
        "contextlib.nullcontext" => {
            let value = p.optional("enter_result")?.unwrap_or(Value::None);
            Value::Manager(Rc::new(crate::context::Manager::Null(value)))
        }
        "contextlib.suppress" => {
            let mut kinds = Vec::new();
            for class in iter(&p.varargs())?.collect()? {
                match class {
                    Value::ErrorClass(of) => kinds.extend_from_slice(of),
                    // As Python, which only says so when something is raised.
                    other => {
                        return Err(Exc::not_lowered(format!(
                            "contextlib.suppress() of a '{}'",
                            other.type_name()
                        )));
                    }
                }
            }
            Value::Manager(Rc::new(crate::context::Manager::Suppress(kinds)))
        }
        "object" => Value::Object(Rc::new(())),
        "chr" => {
            let code = p.positional_only();
            p.finish()?;
            return chr(code);
        }
        // Only as a type: no value here is one.
        "bytearray" | "memoryview" => return Err(Exc::not_lowered(format!("{name}()"))),
        "range" => {
            let a = p.required("start")?;
            let (b, step) = (p.optional("stop")?, p.optional("step")?);
            let (Value::Int(a), None | Some(Value::Int(_)), None | Some(Value::Int(_))) =
                (&a, &b, &step)
            else {
                return Err(Exc::not_lowered("range() with a non-integer"));
            };
            let (from, to) = match b {
                Some(Value::Int(b)) => (*a, b),
                _ => (0, *a),
            };
            let step = match step {
                Some(Value::Int(0)) => {
                    return Err(Exc::new("ValueError", "range() arg 3 must not be zero"));
                }
                Some(Value::Int(step)) => step,
                _ => 1,
            };
            let next = |at: &i64| at.checked_add(step);
            let is_in = |at: &i64| if step > 0 { *at < to } else { *at > to };
            let all = std::iter::successors(Some(from), next).take_while(is_in);
            Value::list(all.map(Value::Int).collect())
        }
        "repr" => Value::str(crate::format::repr(&p.required("obj")?)),
        "reversed" => crate::iter::reversed(&p.required("sequence")?)?.into_value(),
        "round" => {
            let value = p.required("number")?;
            round(&value, &p.optional("ndigits")?.unwrap_or(Value::None))?
        }
        "sorted" => {
            let values = items(&p.required("iterable")?)?;
            let key = p.keyword_only("key").unwrap_or(Value::None);
            let reverse = p.keyword_only("reverse").is_some_and(|v| v.truthy());
            Value::list(sort(ctx, values, &key, reverse)?)
        }
        "markupsafe.Markup" => crate::markup::markup(p.optional("object")?.as_ref()),
        "markupsafe.escape" => crate::markup::escape(&p.required("s")?),
        "markupsafe.escape_silent" => match p.required("s")? {
            Value::None => crate::markup::markup(None),
            given => crate::markup::escape(&given),
        },
        "str" => Value::str(
            p.optional("object")?
                .map_or_else(String::new, |v| crate::format::str(&v)),
        ),
        // The blanks of a text made one each, for a text that then fits.
        // One that does not is cut between words and at hyphens by rules that
        // are not here.
        "textwrap.shorten" => {
            let (text, width) = (p.required("text")?, p.required("width")?);
            // What stands where a text is cut, which one that fits is not.
            let _ = p.keyword_only("placeholder");
            let words = crate::methods::call(ctx, &text, "split", Args::new())?;
            let joined = Args::new().pos(words);
            let whole = crate::methods::call(ctx, &Value::str(" "), "join", joined)?;
            match (&whole, width) {
                (Value::Str(fits), Value::Int(width))
                    if i64::try_from(fits.chars().count()).is_ok_and(|n| n <= width) =>
                {
                    whole
                }
                _ => return Err(Exc::not_lowered("textwrap.shorten() of a text that is cut")),
            }
        }
        "sum" => {
            let values = p.required("iterable")?;
            sum(ctx, &values, p.optional("start")?.unwrap_or(Value::Int(0)))?
        }
        "map" => {
            let f = p.required("function")?;
            let parts = items(&p.varargs())?
                .iter()
                .map(|part| iter(part).map(Iter::into_shared))
                .collect::<R<Vec<_>>>()?;
            if parts.is_empty() {
                return Err(Exc::type_error("map() must have at least two arguments."));
            }
            let ctx = ctx.clone();
            Iter::Map { ctx, f, parts }.into_value()
        }
        "itertools.zip_longest" => {
            let fill = p.keyword_only("fillvalue").unwrap_or(Value::None);
            let parts = items(&p.varargs())?
                .iter()
                .map(iter)
                .collect::<R<Vec<_>>>()?;
            let parts = parts.into_iter().map(Some).collect();
            Iter::ZipLongest { parts, fill }.into_value()
        }
        "eval" => {
            // Python takes none of them by name, and no more than three.
            let text = p.positional_only();
            let globals = p.positional_only().filter(|given| !given.is_none());
            let locals = p.positional_only().filter(|given| !given.is_none());
            let text =
                text.ok_or_else(|| Exc::type_error("eval expected at least 1 argument, got 0"))?;
            p.finish()?;
            let Value::Str(text) = text else {
                return Err(Exc::not_lowered("eval() of a code object"));
            };
            // One that makes what it does not have is asked for it.
            let makes = |names: &Value| names.with_dict(|d| d.factory.is_some());
            // Python's globals are a dictionary and nothing like one, which a
            // frozen one may or may not be. Without any it reads the names of
            // the caller, which nothing here has.
            let globals = match globals {
                None => return Err(Exc::not_lowered("eval() in the names of its caller")),
                Some(given @ Value::Dict(_)) if !makes(&given) => given,
                Some(Value::Dict(_)) => return Err(Exc::not_lowered("eval() in a defaultdict")),
                Some(Value::FrozenDict(_)) => {
                    return Err(Exc::not_lowered("eval() in globals that are frozen"));
                }
                Some(_) => return Err(Exc::type_error("globals must be a dict")),
            };
            // A local goes before a global, and each is read where it is.
            let names = match locals {
                None => vec![globals],
                Some(given @ (Value::Dict(_) | Value::FrozenDict(_))) if !makes(&given) => {
                    vec![given, globals]
                }
                Some(Value::Dict(_) | Value::FrozenDict(_)) => {
                    return Err(Exc::not_lowered("eval() in a defaultdict"));
                }
                // Something else that Python may read as a mapping.
                Some(Value::Instance(_) | Value::StackMap(_)) => {
                    return Err(Exc::not_lowered("eval() in locals that are no dictionary"));
                }
                Some(_) => return Err(Exc::type_error("locals must be a mapping")),
            };
            return crate::literal::expression(ctx, &text, &names);
        }
        "odoo.translate.module" => Value::str(crate::translate::module(&p.required("arg")?)?),
        "odoo.translate.source" => {
            p.required("stack_level")?;
            let mut named = |name| Ok::<_, Exc>(p.optional(name)?.filter(Value::truthy));
            let (module, lang) = (named("module")?, named("lang")?);
            let default = named("default_lang")?;
            crate::translate::source(ctx, module, lang, default)?
        }
        "odoo.translate.text" => {
            let (module, lang) = (p.required("module")?, p.required("lang")?);
            let (source, args) = (p.required("source")?, p.required("args")?);
            crate::translate::formatted(ctx, &module, &lang, source, &args)?
        }
        "ast.literal_eval" => match p.required("node_or_string")? {
            Value::Str(text) => crate::literal::eval(&text)?,
            _ => return Err(Exc::not_lowered("ast.literal_eval() of a node")),
        },
        "json.loads" => match p.required("s")? {
            Value::Str(text) => crate::format::loads(&text)?,
            other => {
                return Err(Exc::type_error(format!(
                    "the JSON object must be str, bytes or bytearray, not {}",
                    other.type_name()
                )));
            }
        },
        "json.dumps" => {
            let value = p.required("obj")?;
            let mut how = crate::format::Json::default();
            if let Some(sort) = p.keyword_only("sort_keys") {
                how.sort_keys = sort.truthy();
            }
            if let Some(ascii) = p.keyword_only("ensure_ascii") {
                how.ascii = ascii.truthy();
            }
            if p.keyword_only("indent").is_some_and(|v| !v.is_none()) {
                return Err(Exc::not_lowered("json.dumps(indent=...)"));
            }
            let default = p.keyword_only("default").filter(|v| !v.is_none());
            how.default = default.as_ref().map(|default| (ctx, default));
            let separators = p.keyword_only("separators").filter(|v| !v.is_none());
            let separators = separators.map(|v| ops::unpack(&v, 2)).transpose()?;
            let separators: Vec<Value> = separators.into_iter().flatten().collect();
            match &*separators {
                [] => {}
                [Value::Str(items), Value::Str(keys)] => {
                    (how.between_items, how.after_key) = (items, keys);
                }
                _ => return Err(Exc::type_error("separators of json.dumps()")),
            }
            Value::str(how.dumps(&value)?)
        }
        "urllib.parse.unquote_plus" => {
            let Value::Str(text) = p.required("string")? else {
                return Err(Exc::not_lowered("unquote_plus() of what is no text"));
            };
            if p.optional("encoding")?.is_some() || p.optional("errors")?.is_some() {
                return Err(Exc::not_lowered("unquote_plus() of another encoding"));
            }
            let text = unquoted(&text.replace('+', " "));
            Value::str(String::from_utf8_lossy(&text).into_owned())
        }
        "urllib.parse.unquote" => {
            let Value::Str(text) = p.required("string")? else {
                return Err(Exc::not_lowered("unquote() of what is no text"));
            };
            let utf8 = |v: &Value| v.is_none() || v.py_eq(&Value::str("utf-8"));
            if !p.optional("encoding")?.as_ref().is_none_or(utf8) {
                return Err(Exc::not_lowered("unquote() of another encoding"));
            }
            let bytes = unquoted(&text);
            match p.optional("errors")? {
                None | Some(Value::None) => {}
                Some(Value::Str(errors)) if &*errors == "replace" => {}
                // Python says which byte it is.
                Some(Value::Str(errors)) if &*errors == "strict" => {
                    if std::str::from_utf8(&bytes).is_err() {
                        return Err(Exc::not_lowered("unquote() of what is no UTF-8"));
                    }
                }
                _ => return Err(Exc::not_lowered("these errors of unquote()")),
            }
            Value::str(String::from_utf8_lossy(&bytes).into_owned())
        }
        "urllib.parse.urlencode" => {
            let query = p.required("query")?;
            if p.nothing_left().is_err() {
                return Err(Exc::not_lowered("urlencode() in another way"));
            }
            let pairs = match &query {
                Value::Dict(_) => crate::methods::call(ctx, &query, "items", Args::new())?,
                Value::List(_) | Value::Tuple(_) => query,
                _ => return Err(Exc::not_lowered("urlencode() of these")),
            };
            let quoted = |value: &Value| match value {
                Value::Bytes(bytes) => quote_plus(bytes),
                value => quote_plus(crate::format::str(value).as_bytes()),
            };
            // One after the other, as what makes a text of one may change the next.
            let mut parts = Vec::new();
            let mut pairs = iter(&pairs)?;
            while let Some(pair) = pairs.next()? {
                // Python looks at the first only.
                if parts.is_empty() && !matches!(pair, Value::Tuple(_)) {
                    let why = "not a valid non-string sequence or mapping object";
                    return Err(Exc::type_error(why));
                }
                let (Value::Tuple(_) | Value::List(_)) = &pair else {
                    return Err(Exc::not_lowered("urlencode() of what are no pairs"));
                };
                let [key, value] = &iter(&pair)?.collect()?[..] else {
                    return Err(Exc::new("ValueError", "expected 2 values to unpack"));
                };
                parts.push(format!("{}={}", quoted(key), quoted(value)));
            }
            Value::str(parts.join("&"))
        }
        "urllib.parse.urlsplit" => {
            let Value::Str(url) = p.required("url")? else {
                return Err(Exc::not_lowered("urlsplit() of what is no text"));
            };
            if p.optional("scheme")?.is_some() || p.optional("allow_fragments")?.is_some() {
                return Err(Exc::not_lowered("urlsplit() with a scheme of its own"));
            }
            Value::tuple(split_url(&url)?.into_iter().map(Value::str).collect())
        }
        "urllib.parse.urlunsplit" => {
            let parts = iter(&p.required("components")?)?.collect()?;
            let parts: Option<Vec<&str>> = parts
                .iter()
                .map(|part| match part {
                    Value::Str(part) => Some(&**part),
                    _ => None,
                })
                .collect();
            let parts = parts.and_then(|parts| <[&str; 5]>::try_from(parts).ok());
            let Some(parts) = parts else {
                return Err(Exc::not_lowered("urlunsplit() of what are no five texts"));
            };
            Value::str(join_url(parts))
        }
        "zip" => {
            let strict = p.keyword_only("strict").is_some_and(|v| v.truthy());
            let parts = items(&p.varargs())?.iter().map(iter).collect::<R<_>>()?;
            Iter::Zip { parts, strict }.into_value()
        }
        "logging.getLogger" => {
            p.optional("name")?;
            Value::Logger
        }
        "odoo.tools.misc.StackMap" => {
            let first = p.optional("m")?.filter(|m| !m.is_none());
            Value::StackMap(Rc::new(RefCell::new(first.into_iter().collect())))
        }
        "hmac.new" => {
            let (key, message) = (p.required("key")?, p.optional("msg")?);
            // Python refuses to choose one, and here is only this one.
            let Some(Value::Builtin("hashlib.sha256")) = p.optional("digestmod")? else {
                return Err(Exc::not_lowered("hmac.new() with another hash"));
            };
            let (Value::Bytes(key), Some(Value::Bytes(message))) = (&key, &message) else {
                return Err(Exc::not_lowered("hmac.new() of what is no bytes"));
            };
            let mut code = Hmac::<Sha256>::new_from_slice(key)
                .map_err(|e| Exc::not_lowered(format!("hmac.new(): {e}")))?;
            code.update(message);
            Value::Digest(code.finalize().into_bytes().as_slice().into())
        }
        "bytes.fromhex" => {
            let (Some(Value::Str(text) | Value::Markup(text)), Ok(())) =
                (p.positional_only(), p.nothing_left())
            else {
                return Err(Exc::type_error("fromhex() takes one str"));
            };
            let digits: Option<Vec<u8>> = text
                .chars()
                .map(|c| c.to_digit(16).and_then(|d| u8::try_from(d).ok()))
                .collect();
            // Python lets blanks stand between the bytes, and says where it is
            // none.
            let Some(digits) = digits.filter(|digits| digits.len() % 2 == 0) else {
                return Err(Exc::not_lowered(
                    "fromhex() of anything but digits in pairs",
                ));
            };
            Value::Bytes(
                digits
                    .chunks(2)
                    .map(|pair| pair[0] * 16 + pair[1])
                    .collect(),
            )
        }
        "base64.urlsafe_b64encode" => {
            let Value::Bytes(given) = p.required("s")? else {
                return Err(Exc::type_error("a bytes-like object is required"));
            };
            Value::Bytes(base64(&given).into_bytes().into())
        }
        "hashlib.sha256" => match p.optional("string")? {
            None => Value::Digest(Sha256::digest([]).as_slice().into()),
            Some(Value::Bytes(bytes)) => Value::Digest(Sha256::digest(bytes).as_slice().into()),
            Some(_) => {
                return Err(Exc::type_error("Strings must be encoded before hashing"));
            }
        },
        _ => crate::date::call(ctx, name, &mut p)?
            .map_or_else(|| crate::sql::call(name, &mut p), |out| Ok(Some(out)))?
            .map_or_else(|| crate::domain::call(name, &mut p), |out| Ok(Some(out)))?
            .map_or_else(
                || crate::regex::function(ctx, name, &mut p),
                |out| Ok(Some(out)),
            )?
            .ok_or_else(|| Exc::not_lowered(format!("{name}()")))?,
    };
    p.finish()?;
    Ok(out)
}

fn command(code: i64, id: Value, values: Value) -> Value {
    Value::tuple(vec![Value::Int(code), id, values])
}

/// `functools.partial(function, ...)`: a function that is called with these
/// arguments before those that it is given.
fn partial(ctx: &Ctx, args: Args) -> R {
    // One call may not say it twice; the later one says it instead.
    let said_once = |args: &Args| {
        let mut names = args.kw.iter().map(|(name, _)| name).enumerate();
        match names.find(|(at, name)| args.kw[..*at].iter().any(|(n, _)| n == *name)) {
            None => Ok(()),
            Some((_, name)) => Err(Exc::type_error(format!(
                "{PARTIAL}() got multiple values for keyword argument '{name}'"
            ))),
        }
    };
    said_once(&args)?;
    let mut given = args.pos.into_iter();
    let function = given
        .next()
        .ok_or_else(|| Exc::type_error("type 'partial' takes at least one argument"))?;
    let is_callable = call(ctx, "callable", Args::new().pos(function.clone()))?;
    if !is_callable.truthy() {
        return Err(Exc::type_error("the first argument must be callable"));
    }
    let (given, named) = (given.collect::<Vec<_>>(), args.kw);
    Ok(crate::call::func(PARTIAL, move |ctx, later| {
        said_once(&later)?;
        let mut kw = named.clone();
        for (name, value) in later.kw {
            match kw.iter_mut().find(|(known, _)| *known == name) {
                Some((_, old)) => *old = value,
                None => kw.push((name, value)),
            }
        }
        let pos = given.iter().cloned().chain(later.pos).collect();
        crate::call::call(ctx, &function, Args { pos, kw })
    }))
}

/// `getattr` with a name only the run knows. A method comes with its record.
fn get_named(ctx: &Ctx, value: &Value, name: &Value) -> R {
    let Value::Str(name) = name else {
        return Err(Exc::type_error("attribute name must be string"));
    };
    let find = |names: &[&'static str]| names.iter().copied().find(|n| *n == &**name);
    let method = || Err(Exc::not_lowered(format!("getattr of the method {name}")));
    match value {
        Value::Class(_) | Value::Instance(_) => {
            crate::class::attr(ctx, value, name)?.ok_or_else(|| ops::no_attribute(value, name))
        }
        // In the order of `recordset::attr`, which has the names that it knows.
        Value::Records(r)
            if let Some(name) =
                find(crate::recordset::ATTRIBUTES).or_else(|| find(crate::recordset::NAMES)) =>
        {
            crate::recordset::attr(ctx, r, name.into())
        }
        Value::Records(r) if let Some(method) = ctx.method(&r.model, name) => {
            let (of, name) = (value.clone(), method.name);
            Ok(crate::func(name, move |ctx, args| {
                ops::call_method(ctx, &of, name, args)
            }))
        }
        Value::Records(r) if let Some(value) = ctx.host.model_attr(&r.model, name) => Ok(value),
        Value::Records(r) if let Some(getter) = ctx.getter(&r.model, name) => {
            (getter.f)(ctx, Args::new().pos(Value::Records(Rc::clone(r))))
        }
        Value::Records(r) if ctx.host.field_type(&r.model, name).is_some() => {
            crate::recordset::field(ctx, r, name)
        }
        Value::Records(_) => Err(ops::no_attribute(value, name)),
        Value::Dict(_) | Value::FrozenDict(_)
            if let Some(name) = find(&["keys", "items", "values", "get"]) =>
        {
            ops::attr(ctx, value, name)
        }
        Value::Tuple(_) | Value::List(_) | Value::Set(_) | Value::FrozenSet(_) | Value::Str(_)
            if matches!(&**name, "keys" | "items" | "values") =>
        {
            Err(ops::no_attribute(value, name))
        }
        // Of a type only whether its values can be iterated.
        Value::Builtin(of) if &**name == "__iter__" => {
            let has = [
                "str",
                "bytes",
                "list",
                "tuple",
                "dict",
                "frozendict",
                "set",
                "frozenset",
                "dict_keys",
                "dict_values",
                "dict_items",
                "Model",
                "iterator",
                "map",
                "filter",
                "range",
            ];
            let not = [
                "int",
                "float",
                "bool",
                "NoneType",
                "Field",
                "function",
                "datetime.date",
            ];
            match (has.contains(of), not.contains(of)) {
                (true, _) => Ok(crate::func("__iter__", |_, args| {
                    iter(args.pos.first().unwrap_or(&Value::None)).map(Iter::into_value)
                })),
                (_, true) => Err(ops::no_attribute(value, name)),
                _ => Err(Exc::not_lowered(format!("getattr({of}, '__iter__')"))),
            }
        }
        Value::Field(field) => crate::class::field_named(ctx, value, field, name)?
            .ok_or_else(|| ops::no_attribute(value, name)),
        // One that it was not given may be Python's own.
        Value::Func(f) if f.given(name).is_some() => {
            f.given(name).ok_or_else(|| ops::no_attribute(value, name))
        }
        Value::Env(_) | Value::Fields(..) | Value::Func(_) | Value::Builtin(_) => Err(
            Exc::not_lowered(format!("getattr({}, '{name}')", value.type_name())),
        ),
        Value::Sql(_) if &**name == "join" => method(),
        Value::Sql(sql) => sql.attr(name),
        _ => match crate::date::attr(value, name) {
            Some(part) => Ok(part),
            None if find(crate::methods::NAMES).is_some() => method(),
            None => Err(ops::no_attribute(value, name)),
        },
    }
}

/// `len(value)`.
pub fn len(value: &Value) -> R<i64> {
    let n = match value {
        Value::Instance(_) if let Some(n) = crate::class::len(value)? => return Ok(n),
        Value::Bytes(b) => b.len(),
        Value::Str(s) | Value::Markup(s) => s.chars().count(),
        Value::Tuple(t) => t.len(),
        Value::List(l) => l.borrow().len(),
        Value::Dict(d) | Value::View(d, _) => d.borrow().map.len(),
        Value::FrozenDict(d) => d.map.len(),
        Value::Set(_) | Value::FrozenSet(_) => value.with_set(Set::len),
        Value::Records(r) => r.ids.len(),
        other => {
            return Err(Exc::type_error(format!(
                "object of type '{}' has no len()",
                other.type_name()
            )));
        }
    };
    i64::try_from(n).map_err(|_| Exc::not_lowered("len()"))
}

/// `bytes(source, encoding, errors)`.
fn bytes(ctx: &Ctx, source: Option<Value>, how: (Option<Value>, Option<Value>)) -> R {
    let encoding = crate::methods::codec("bytes", "encoding", how.0)?;
    let errors = crate::methods::codec("bytes", "errors", how.1)?;
    let source = match source {
        // A text of a class of its own is one.
        Some(Value::Markup(text)) => Some(Value::Str(text)),
        source => source,
    };
    Ok(match (source, encoding, errors) {
        (None, None, None) => Value::Bytes(Rc::from([])),
        (Some(text @ Value::Str(_)), Some(encoding), errors) => {
            let mut how = Args::new().pos(Value::Str(encoding));
            if let Some(errors) = errors {
                how = how.pos(Value::Str(errors));
            }
            ops::call_method(ctx, &text, "encode", how)?
        }
        (Some(Value::Str(_)), None, _) => {
            return Err(Exc::type_error("string argument without an encoding"));
        }
        (_, Some(_), _) => {
            return Err(Exc::type_error("encoding without a string argument"));
        }
        (_, _, Some(_)) => {
            return Err(Exc::type_error("errors without a string argument"));
        }
        (Some(source), None, None) => match source {
            bytes @ Value::Bytes(_) => bytes,
            Value::Bool(size) => Value::Bytes(zeros(i64::from(size))?),
            Value::Int(size) => Value::Bytes(zeros(size)?),
            // A member of an `IntEnum` is its number.
            Value::Instance(i) if let Some(size) = i.number => Value::Bytes(zeros(size)?),
            items @ (Value::List(_) | Value::Tuple(_) | Value::Set(_) | Value::FrozenSet(_)) => {
                let byte = |item: &Value| {
                    let number = match item {
                        Value::Bool(b) => i64::from(*b),
                        Value::Int(i) => *i,
                        Value::Instance(i) if let Some(number) = i.number => number,
                        Value::Instance(_) if crate::class::has(item, "__index__")? => {
                            return Err(Exc::not_lowered("a byte that __index__ gives"));
                        }
                        other => {
                            return Err(Exc::type_error(format!(
                                "'{}' object cannot be interpreted as an integer",
                                other.type_name()
                            )));
                        }
                    };
                    u8::try_from(number)
                        .map_err(|_| Exc::new("ValueError", "bytes must be in range(0, 256)"))
                };
                let items = iter(&items)?.collect()?;
                Value::Bytes(items.iter().map(byte).collect::<R<Vec<u8>>>()?.into())
            }
            other => {
                let what = other.type_name();
                return Err(Exc::not_lowered(format!("bytes() of a '{what}'")));
            }
        },
    })
}

/// The most zeros that a program gets at once, 256 MiB. Rust ends the process
/// when there is no room for a shared slice, so what a program can ask for by a
/// number stays within what any other value here may take.
pub(crate) const MOST_BYTES: usize = 1 << 28;

/// So many zeros, as far as there is room for them.
fn zeros(size: i64) -> R<Rc<[u8]>> {
    /// What an object of `bytes` takes besides its bytes in CPython.
    const HEAD: i64 = 33;
    if size > i64::MAX - HEAD {
        return Err(Exc::new("OverflowError", "byte string is too large"));
    }
    let size = usize::try_from(size).map_err(|_| Exc::new("ValueError", "negative count"))?;
    if size > MOST_BYTES {
        // Python has them when there is room, and an error when there is none.
        let room = Vec::<u8>::new().try_reserve_exact(size);
        room.map_err(|_| Exc::new("MemoryError", ""))?;
        return Err(Exc::not_lowered(format!("{size} bytes at once")));
    }
    // The slice itself is what is allocated, and nothing besides.
    Ok(std::iter::repeat_n(0, size).collect())
}

/// `chr(code)`.
fn chr(code: Option<Value>) -> R {
    Ok(match code {
        None => {
            let what = "chr() takes exactly one argument (0 given)";
            return Err(Exc::type_error(what));
        }
        Some(Value::Bool(code)) => Value::str(if code { "\u{1}" } else { "\0" }),
        Some(Value::Int(code)) if i32::try_from(code).is_err() => {
            let what = "Python int too large to convert to C int";
            return Err(Exc::new("OverflowError", what));
        }
        Some(Value::Int(code)) => {
            let Some(code) = u32::try_from(code).ok().filter(|c| *c <= 0x10_FFFF) else {
                let what = "chr() arg not in range(0x110000)";
                return Err(Exc::new("ValueError", what));
            };
            // One of the surrogates is a text in Python and none here.
            let Some(one) = char::from_u32(code) else {
                return Err(Exc::not_lowered("chr() of a surrogate"));
            };
            Value::str(one.to_string())
        }
        Some(other) => {
            let what = other.type_name();
            return Err(Exc::not_lowered(format!("chr() of a '{what}'")));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_an_environment() {
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), &[], 12);
        let is = |value| is_instance(&ctx, &value, &Value::Builtin("odoo.Environment")).unwrap();
        assert!(is(Value::Env(Rc::default())) && !is(Value::None));
    }

    /// The last map that has a key answers, and `popmap` uncovers the others.
    #[test]
    fn a_stack_of_maps() {
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), &[], 12);
        let map = |value| {
            let mut map = Dict::default();
            map.insert(Value::str("k"), Value::Int(value)).unwrap();
            Args::new().pos(Value::dict(map))
        };
        let stack = call(&ctx, "odoo.tools.misc.StackMap", Args::new()).unwrap();
        let get = || ops::getitem(&ctx, &stack, &Value::str("k"));
        let missing = get().err().unwrap();
        assert_eq!(&*missing.kind, "KeyError");
        for value in [1, 2] {
            ops::call_method(&ctx, &stack, "pushmap", map(value)).unwrap();
        }
        ops::call_method(&ctx, &stack, "pushmap", Args::new()).unwrap();
        for value in [2, 2, 1] {
            assert!(get().unwrap().py_eq(&Value::Int(value)));
            ops::call_method(&ctx, &stack, "popmap", Args::new()).unwrap();
        }
        assert!(get().is_err() && !stack.truthy());
    }

    /// The class of a model is a value: records are asked whether they are of
    /// it, and nothing is of `typing.Never`.
    #[test]
    fn a_model_is_a_class_that_records_are_of() {
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), &[], 12);
        let env = Rc::new(crate::Env::default());
        let records = Value::records("a.model", vec![1], env);
        let model = |name: &str| Value::Model(name.into());
        let asked =
            |name: &'static str, a: Value, b: Value| call(&ctx, name, Args::new().pos(a).pos(b));
        let is = |of: Value| asked("isinstance", records.clone(), of);
        assert!(is(model("a.model")).unwrap().truthy());
        // What a host does not know of, it does not answer for.
        assert_eq!(&*is(model("another")).unwrap_err().kind, "NotLoweredError");
        assert!(!is(Value::Builtin("typing.Never")).unwrap().truthy());
        assert!(
            !asked("isinstance", Value::Int(1), Value::Builtin("typing.Never"))
                .unwrap()
                .truthy()
        );
        assert!(
            asked("issubclass", model("a.model"), model("a.model"))
                .unwrap()
                .truthy()
        );
        let refused = asked(
            "issubclass",
            Value::Builtin("int"),
            Value::Builtin("object"),
        );
        assert_eq!(&*refused.unwrap_err().kind, "NotLoweredError");
    }

    /// `browse([False])` is one record that is none of the database, which a
    /// host without such records has as 0.
    #[test]
    fn a_record_that_is_none_of_the_database() {
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), &[], 12);
        let records = Value::records("a.model", vec![1], Rc::new(crate::Env::default()));
        let none = Value::list(vec![Value::Bool(false)]);
        let browsed = ops::call_method(&ctx, &records, "browse", Args::new().pos(none)).unwrap();
        let Value::Records(browsed) = browsed else {
            panic!("no records");
        };
        assert_eq!(&*browsed.ids, [0]);
    }

    /// A command begins with the constant of its name.
    #[test]
    fn commands_have_their_numbers() {
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), &[], 12);
        let functions = NAMES.iter().filter(|n| n.starts_with("odoo.Command."));
        let mut checked = 0;
        for name in functions {
            let args = match *name {
                "odoo.Command.clear" => Args::new(),
                "odoo.Command.update" => Args::new().pos(Value::Int(1)).pos(Value::None),
                _ => Args::new().pos(Value::Int(1)),
            };
            let made = call(&ctx, name, args);
            let first = made.and_then(|c| ops::getitem(&ctx, &c, &Value::Int(0)));
            let upper = name.rsplit('.').next().map(str::to_uppercase);
            let own = constant(&format!("odoo.Command.{}", upper.unwrap_or_default()));
            assert!(
                matches!((first, own), (Ok(a), Ok(b)) if a.py_eq(&b)),
                "{name}"
            );
            checked += 1;
        }
        assert_eq!(checked, 7);
    }

    #[test]
    fn there_is_not_always_room() {
        let raised = super::zeros(1 << 61).unwrap_err();
        assert_eq!(&*raised.kind, "MemoryError");
        let raised = super::zeros(i64::try_from(super::MOST_BYTES).unwrap() + 1).unwrap_err();
        assert_eq!(&*raised.kind, "NotLoweredError");
        assert_eq!(super::zeros(3).unwrap().len(), 3);
    }
}
