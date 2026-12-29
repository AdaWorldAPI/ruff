//! `str()`, `repr()`, format specifications and `%` formatting.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;

use crate::call::Args;
use crate::iter::Part;
use crate::value::{Dict, Exc, Key, R, Value};

/// `repr` of a float: the shortest digits that read back, in Python's layout.
pub fn float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf" } else { "-inf" }.into();
    }
    let e = format!("{f:e}");
    let (digits, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..16).contains(&exp) {
        let plain = format!("{f}");
        if plain.contains('.') {
            plain
        } else {
            plain + ".0"
        }
    } else {
        format!(
            "{digits}e{}{:02}",
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    }
}

/// `str(value)`.
pub fn str(value: &Value) -> String {
    match value {
        Value::Str(s) | Value::Markup(s) => s.to_string(),
        Value::Date(d) => d.to_string(),
        Value::DateTime(d) => d.to_string(),
        Value::Span(n) => crate::date::span_str(*n),
        Value::Instance(_) => crate::class::text(value, "__str__"),
        Value::Error(e) => e.message.clone(),
        Value::Builtin("datetime.time.min") => "00:00:00".into(),
        Value::Builtin("datetime.time.max") => "23:59:59.999999".into(),
        value => repr(value),
    }
}

fn bytes_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = format!("b{quote}");
    for byte in bytes {
        match byte {
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7e => {
                if char::from(*byte) == quote {
                    out.push('\\');
                }
                out.push(char::from(*byte));
            }
            _ => {
                let _ = write!(out, "\\x{byte:02x}");
            }
        }
    }
    out.push(quote);
    out
}

pub(crate) fn quoted(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if is_printable(c) => out.push(c),
            c => {
                let code = u32::from(c);
                let _ = match code {
                    0..=0xff => write!(out, "\\x{code:02x}"),
                    0x100..=0xffff => write!(out, "\\u{code:04x}"),
                    _ => write!(out, "\\U{code:08x}"),
                };
            }
        }
    }
    out.push(quote);
    out
}

/// `str.isprintable` of one character: no control, separator, or character
/// without a meaning. Rust's `Debug` of a text asks the same of each, but
/// escapes also what joins the character before it, a mark, which Python shows.
/// Its Unicode can be a newer one than Python's, which shows in characters that
/// only the newer one has.
fn is_printable(c: char) -> bool {
    /// The marks around a character, which no name may have.
    const AROUND: [std::ops::RangeInclusive<char>; 5] = [
        '\u{488}'..='\u{489}',
        '\u{1abe}'..='\u{1abe}',
        '\u{20dd}'..='\u{20e0}',
        '\u{20e2}'..='\u{20e4}',
        '\u{a670}'..='\u{a672}',
    ];
    if c.is_ascii() {
        return c == ' ' || c.is_ascii_graphic();
    }
    // The two that join or part what is beside them may stand in a name.
    (unicode_ident::is_xid_continue(c) && !matches!(c, '\u{200c}' | '\u{200d}'))
        || AROUND.iter().any(|marks| marks.contains(&c))
        || c.escape_debug().len() == 1
}

/// `str(value)`, unless a special method raised.
pub fn text(value: &Value) -> R<String> {
    let text = str(value);
    crate::call::settled(Ok(text))
}

/// `repr(value)`, unless a special method raised.
pub fn shown(value: &Value) -> R<String> {
    let text = repr(value);
    crate::call::settled(Ok(text))
}

/// A list, a dictionary, or a view of one, by where it is kept.
type Place = (*const (), Option<Part>);

thread_local! {
    /// What is shown now, for what holds itself.
    static SHOWN: RefCell<Vec<Place>> = const { RefCell::new(Vec::new()) };
}

/// What `show` gives, or `again` while that is still at work on the same.
fn once<T>(of: &Rc<T>, part: Option<Part>, again: &str, show: impl FnOnce() -> String) -> String {
    /// Ends the showing, also when it panics.
    struct Shown;
    impl Drop for Shown {
        fn drop(&mut self) {
            SHOWN.with_borrow_mut(Vec::pop);
        }
    }
    let place = (Rc::as_ptr(of).cast(), part);
    if SHOWN.with_borrow(|shown| shown.contains(&place)) {
        return again.to_owned();
    }
    SHOWN.with_borrow_mut(|shown| shown.push(place));
    let _shown = Shown;
    show()
}

/// The entries of a dictionary, each asked for by its place once those before
/// it are shown: the text of an object among them may change the dictionary.
fn pairs(at: impl Fn(usize) -> Option<(Value, Value)>) -> String {
    let shown = (0..).map_while(at);
    let shown = shown.map(|(k, v)| format!("{}: {}", repr(&k), repr(&v)));
    shown.collect::<Vec<_>>().join(", ")
}

fn entry(dict: &Dict, at: usize) -> Option<(Value, Value)> {
    let (k, v) = dict.map.get_index(at)?;
    Some((k.0.clone(), v.clone()))
}

/// `repr(value)`.
pub fn repr(value: &Value) -> String {
    let join = |items: &mut dyn Iterator<Item = String>| items.collect::<Vec<_>>().join(", ");
    match value {
        Value::Unbound => "<unbound>".into(),
        Value::None => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => float_repr(*f),
        Value::Str(s) => quoted(s),
        Value::Markup(s) => format!("Markup({})", quoted(s)),
        Value::Date(d) => d.repr(),
        Value::DateTime(d) => d.repr(),
        Value::Bytes(b) => bytes_repr(b),
        Value::Span(n) => crate::date::span_repr(*n),
        Value::Delta(r) => r.repr(),
        Value::Sql(s) => s.repr(),
        Value::Domain(d) => repr(&Value::list(d.items())),
        Value::Tuple(t) if t.len() == 1 => format!("({},)", repr(&t[0])),
        Value::Tuple(t) => format!("({})", join(&mut t.iter().map(repr))),
        // The text of an object in it may change it meanwhile.
        Value::List(l) => once(l, None, "[...]", || {
            let item = |at: usize| l.borrow().get(at).cloned();
            let items = (0..).map_while(item).map(|item| repr(&item));
            format!("[{}]", items.collect::<Vec<_>>().join(", "))
        }),
        Value::Dict(d) => once(d, None, "{...}", || {
            let body = pairs(|at| entry(&d.borrow(), at));
            match d.borrow().factory {
                Some(Value::Builtin("collections.Counter")) => format!("Counter({{{body}}})"),
                _ => format!("{{{body}}}"),
            }
        }),
        Value::FrozenDict(d) => format!("frozendict({{{}}})", pairs(|at| entry(d, at))),
        Value::Set(_) | Value::FrozenSet(_) => {
            let items: Vec<Value> = value.with_set(|s| s.values().collect());
            let body = join(&mut items.iter().map(repr));
            match value {
                _ if body.is_empty() => format!("{}()", value.type_name()),
                Value::FrozenSet(_) => format!("frozenset({{{body}}})"),
                _ => format!("{{{body}}}"),
            }
        }
        Value::Records(r) => match &*r.ids {
            [id] => format!("{}({id},)", r.model),
            ids => format!(
                "{}({})",
                r.model,
                join(&mut ids.iter().map(ToString::to_string))
            ),
        },
        // A view is known by its dictionary, so another view of it in the
        // dictionary ends here too, where Python shows it once more.
        Value::View(dict, part) => once(dict, Some(*part), "...", || {
            let dict = dict.borrow().clone();
            let (name, items): (_, Vec<Value>) = match part {
                Part::Keys => ("keys", dict.map.keys().map(|k| k.0.clone()).collect()),
                Part::Values => ("values", dict.map.values().cloned().collect()),
                Part::Items => {
                    let pair = |(k, v): (&Key, &Value)| Value::tuple(vec![k.0.clone(), v.clone()]);
                    ("items", dict.map.iter().map(pair).collect())
                }
            };
            format!("dict_{name}({})", repr(&Value::list(items)))
        }),
        Value::Func(f) => format!("<function {}>", f.name),
        Value::Builtin("NotImplemented") => "NotImplemented".into(),
        // The two times of day that there are.
        Value::Builtin("datetime.time.min") => "datetime.time(0, 0)".into(),
        Value::Builtin("datetime.time.max") => "datetime.time(23, 59, 59, 999999)".into(),
        Value::Class(c) => format!("<class '{}'>", c.name),
        Value::Instance(_) => crate::class::text(value, "__repr__"),
        Value::ErrorClass(kinds) => {
            format!("<class '{}'>", kinds.first().copied().unwrap_or_default())
        }
        Value::Error(e) => {
            let kind = e.kind.rsplit('.').next().unwrap_or_default();
            let shown = match &*e.message {
                "" => String::new(),
                message => repr(&Value::str(message)),
            };
            format!("{kind}({shown})")
        }
        Value::Builtin(n) => format!("<built-in {n}>"),
        other => format!("<{}>", other.type_name()),
    }
}

/// `json.dumps(value)`.
pub fn json(value: &Value) -> R<String> {
    Json::default().dumps(value)
}

/// How `json.dumps` writes.
pub(crate) struct Json<'a> {
    pub sort_keys: bool,
    pub ascii: bool,
    pub between_items: &'a str,
    pub after_key: &'a str,
    /// What makes something else of a value that JSON does not have.
    pub default: Option<(&'a crate::Ctx, &'a Value)>,
}

impl Default for Json<'_> {
    fn default() -> Self {
        Self {
            sort_keys: false,
            ascii: true,
            between_items: ", ",
            after_key: ": ",
            default: None,
        }
    }
}

impl Json<'_> {
    pub(crate) fn dumps(&self, value: &Value) -> R<String> {
        json_within(value, &mut Vec::new(), self)
    }
}

/// `outer` are the lists and dictionaries that the value is in, and what
/// `default` was asked for: one that is in itself has no end.
fn json_within(value: &Value, outer: &mut Vec<Value>, how: &Json) -> R<String> {
    let has_own = matches!(
        value,
        Value::None
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Float(_)
            | Value::Str(_)
            | Value::Tuple(_)
    );
    if has_own {
        return json_text(value, outer, how);
    }
    let same = |other: &Value| match (value, other) {
        // These are the same when they are equal.
        (Value::Date(_), Value::Date(_)) | (Value::Span(_), Value::Span(_)) => value.py_eq(other),
        _ => crate::ops::is(value, other),
    };
    if outer.iter().any(same) {
        return Err(Exc::new("ValueError", "Circular reference detected"));
    }
    if outer.len() == 500 {
        return Err(Exc::not_lowered("JSON of 500 levels"));
    }
    outer.push(value.clone());
    let text = json_text(value, outer, how);
    outer.pop();
    text
}

fn json_text(value: &Value, outer: &mut Vec<Value>, how: &Json) -> R<String> {
    let number = |f: f64| match f {
        f if f.is_nan() => "NaN".into(),
        f64::INFINITY => "Infinity".into(),
        f64::NEG_INFINITY => "-Infinity".into(),
        f => float_repr(f),
    };
    Ok(match value {
        Value::None => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Instance(i) if let Some(n) = i.number => n.to_string(),
        Value::Instance(i) if let Some(real) = i.real => number(real),
        Value::Float(f) => number(*f),
        Value::Str(s) => json_quoted(s, how.ascii),
        Value::Tuple(_) | Value::List(_) => {
            // `default` may change a list, so it is asked again for each item.
            let item = |at: usize| match value {
                Value::List(l) => l.borrow().get(at).cloned(),
                Value::Tuple(t) => t.get(at).cloned(),
                _ => None,
            };
            let mut items = Vec::new();
            while let Some(item) = item(items.len()) {
                items.push(json_within(&item, outer, how)?);
            }
            format!("[{}]", items.join(how.between_items))
        }
        Value::Dict(_) | Value::FrozenDict(_) => {
            // The items as they are now, as Python takes them.
            let now = value.with_dict(Dict::clone);
            let items = {
                let d = &now;
                let item = |(key, value): (&crate::value::Key, &Value)| {
                    let key = match &key.0 {
                        Value::Str(s) => json_quoted(s, how.ascii),
                        k @ (Value::None | Value::Bool(_) | Value::Int(_) | Value::Float(_)) => {
                            format!("\"{}\"", json(k)?)
                        }
                        other => {
                            return Err(Exc::type_error(format!(
                                "keys must be str, int, float, bool or None, not {}",
                                other.type_name()
                            )));
                        }
                    };
                    let value = json_within(value, outer, how)?;
                    Ok(format!("{key}{}{value}", how.after_key))
                };
                let mut items: Vec<(&crate::value::Key, &Value)> = d.map.iter().collect();
                if how.sort_keys {
                    let mut refused = None;
                    items.sort_by(|(a, _), (b, _)| {
                        let order = crate::ops::compare(&a.0, &b.0);
                        order
                            .unwrap_or_else(|e| {
                                refused = Some(e);
                                None
                            })
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    if let Some(refused) = refused {
                        return Err(refused);
                    }
                }
                items.into_iter().map(item).collect::<R<Vec<String>>>()?
            };
            format!("{{{}}}", items.join(how.between_items))
        }
        other if let Some((ctx, default)) = how.default => {
            let made = crate::call::call(ctx, default, Args::new().pos(other.clone()))?;
            json_within(&made, outer, how)?
        }
        other => {
            return Err(Exc::type_error(format!(
                "Object of type {} is not JSON serializable",
                other.type_name()
            )));
        }
    })
}

/// A JSON string, in ASCII when asked for.
fn json_quoted(text: &str, ascii: bool) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            c if !ascii && c >= ' ' => out.push(c),
            c => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
    out
}

/// `%e` layout: at least two exponent digits.
fn exponent(f: f64, precision: usize) -> String {
    let s = format!("{f:.precision$e}");
    let (digits, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    format!(
        "{digits}e{}{:02}",
        if exp < 0 { '-' } else { '+' },
        exp.abs()
    )
}

fn as_float(value: &Value) -> R<f64> {
    match value {
        Value::Float(f) => Ok(*f),
        Value::Int(i) => Ok(crate::ops::float(*i)),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        Value::Instance(i) if let Some(real) = i.real => Ok(real),
        other => Err(Exc::type_error(format!(
            "must be real number, not {}",
            other.type_name()
        ))),
    }
}

fn number(value: &Value, kind: char, precision: usize) -> R<String> {
    let f = as_float(value)?;
    if !f.is_finite() {
        return Ok(float_repr(f));
    }
    Ok(match kind {
        'e' => exponent(f, precision),
        _ => format!("{f:.precision$}"),
    })
}

/// `format(value, spec)`, for the specifications
/// `[[fill]align][0][width][.precision][type]` with the types `s d f e x X %`.
pub fn format(value: &Value, spec: &str) -> R<String> {
    if spec.is_empty() {
        return Ok(str(value));
    }
    let unsupported = || Exc::not_lowered(format!("the format specification '{spec}'"));
    let is_align = |c: &char| matches!(c, '<' | '>' | '=' | '^');
    let mut start = spec.chars();
    let (first, second) = (start.next(), start.next());
    let (fill, align, mut rest) = match (first, second.filter(is_align)) {
        (Some(fill), Some(align)) => (fill, Some(align), start.as_str()),
        (Some(align), None) if is_align(&align) => (' ', Some(align), &spec[1..]),
        _ => (' ', None, spec),
    };
    let zero = rest.starts_with('0');
    let digits = |s: &str| s.chars().take_while(char::is_ascii_digit).count();
    let n = digits(rest);
    let width: usize = rest[..n].parse().unwrap_or(0);
    rest = &rest[n..];
    let mut precision = None;
    if let Some(after) = rest.strip_prefix('.') {
        let n = digits(after);
        precision = Some(after[..n].parse::<usize>().map_err(|_| unsupported())?);
        rest = &after[n..];
    }
    let (body, right) = match (rest, value) {
        ("f" | "F", _) => (number(value, 'f', precision.unwrap_or(6))?, true),
        ("e", _) => (number(value, 'e', precision.unwrap_or(6))?, true),
        ("%", _) => (
            number(
                &Value::Float(as_float(value)? * 100.0),
                'f',
                precision.unwrap_or(6),
            )? + "%",
            true,
        ),
        ("d" | "", Value::Int(i)) if precision.is_none() => (i.to_string(), true),
        ("x" | "X", Value::Int(i)) if precision.is_none() => {
            let sign = if *i < 0 { "-" } else { "" };
            let digits = format!("{:x}", i.unsigned_abs());
            let digits = if rest == "X" {
                digits.to_uppercase()
            } else {
                digits
            };
            (sign.to_owned() + &digits, true)
        }
        ("s" | "", Value::Str(s) | Value::Markup(s)) => (
            s.chars().take(precision.unwrap_or(usize::MAX)).collect(),
            false,
        ),
        _ => return Err(unsupported()),
    };
    if align == Some('=') && !right {
        let why = "'=' alignment not allowed in string format specifier";
        return Err(Exc::new("ValueError", why));
    }
    // A zero before the width fills, and it is put behind the sign of a number.
    let fill = if zero && fill == ' ' && !spec.starts_with(' ') {
        '0'
    } else {
        fill
    };
    let align = align.unwrap_or(match (right, zero) {
        (true, true) => '=',
        (true, false) => '>',
        (false, _) => '<',
    });
    let pad = width.saturating_sub(body.chars().count());
    let filled = |n: usize| fill.to_string().repeat(n);
    Ok(match align {
        '=' => {
            let (sign, digits) = body.strip_prefix('-').map_or(("", &*body), |d| ("-", d));
            format!("{sign}{}{digits}", filled(pad))
        }
        '>' => filled(pad) + &body,
        '^' => filled(pad / 2) + &body + &filled(pad - pad / 2),
        _ => body + &filled(pad),
    })
}

/// `template.format(...)`. A field is a number or a name; its attributes and
/// items are not supported.
pub fn template(template: &str, args: &Args) -> R {
    let mut next = Some(0);
    fields(template, args, &mut next, 2).map(Value::str)
}

/// Fill in the fields, and those within their specifications, as deep as
/// `depth` says. `next` counts the fields without a name, until one has a number.
fn fields(template: &str, args: &Args, next: &mut Option<usize>, depth: usize) -> R<String> {
    let wrong = |why: &str| Exc::new("ValueError", why);
    if depth == 0 {
        return Err(wrong("Max string recursion exceeded"));
    }
    let mut out = String::new();
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let brace = &rest[at..=at];
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix(brace) {
            out.push_str(brace);
            rest = after;
            continue;
        }
        if brace == "}" {
            return Err(wrong("Single '}' encountered in format string"));
        }
        let mut open = 1;
        let end = rest.find(|c| {
            open += i32::from(c == '{') - i32::from(c == '}');
            open == 0
        });
        let end = end.ok_or_else(|| wrong("expected '}' before end of string"))?;
        let field = &rest[..end];
        rest = &rest[end + 1..];
        let (field, spec) = field.split_once(':').unwrap_or((field, ""));
        let (field, conversion) = field.split_once('!').map_or((field, ""), |(f, c)| (f, c));
        if field.contains(['.', '[']) {
            return Err(Exc::not_lowered(format!("the format field {field:?}")));
        }
        let at = if field.is_empty() {
            let at = next.ok_or_else(|| {
                wrong("cannot switch from manual field specification to automatic field numbering")
            })?;
            *next = Some(at + 1);
            Some(at)
        } else if field.bytes().all(|b| b.is_ascii_digit()) {
            if next.is_some_and(|n| n > 0) {
                return Err(wrong(
                    "cannot switch from automatic field numbering to manual field specification",
                ));
            }
            *next = None;
            field.parse().ok()
        } else {
            None
        };
        let value = match at {
            Some(at) => args.pos.get(at).ok_or_else(|| {
                let why = "Replacement index {} out of range for positional args tuple";
                Exc::new("IndexError", why.replace("{}", &at.to_string()))
            })?,
            None => {
                let named = args.kw.iter().find(|(name, _)| &**name == field);
                let missing = || Exc::new("KeyError", repr(&Value::str(field)));
                &named.ok_or_else(missing)?.1
            }
        };
        let spec = if spec.contains(['{', '}']) {
            fields(spec, args, next, depth - 1)?
        } else {
            spec.to_owned()
        };
        out.push_str(&match conversion {
            "" => format(value, &spec)?,
            "r" => format(&Value::str(repr(value)), &spec)?,
            "s" => format(&Value::str(str(value)), &spec)?,
            other => return Err(Exc::not_lowered(format!("the conversion !{other}"))),
        });
    }
    out.push_str(rest);
    Ok(out)
}

/// `template % args`.
pub fn percent(template: &str, args: &Value) -> R {
    let mut positional = match args {
        Value::Tuple(t) => t.to_vec(),
        other => vec![other.clone()],
    }
    .into_iter();
    let mut out = String::new();
    let mut rest = template;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let mut named = None;
        if let Some(after) = rest.strip_prefix('(') {
            let end = after
                .find(')')
                .ok_or_else(|| Exc::new("ValueError", "incomplete format key"))?;
            named = Some(&after[..end]);
            rest = &after[end + 1..];
        }
        let next = |positional: &mut std::vec::IntoIter<Value>| {
            positional
                .next()
                .ok_or_else(|| Exc::type_error("not enough arguments for format string"))
        };
        let zero = rest.starts_with('0');
        let take =
            |rest: &mut &str, positional: &mut std::vec::IntoIter<Value>| -> R<Option<i64>> {
                if let Some(after) = rest.strip_prefix('*') {
                    *rest = after;
                    return match next(positional)? {
                        Value::Int(i) => Ok(Some(i)),
                        _ => Err(Exc::type_error("* wants int")),
                    };
                }
                let n = rest.chars().take_while(char::is_ascii_digit).count();
                let v = rest[..n].parse().ok();
                *rest = &rest[n..];
                Ok(v)
            };
        // A negative width, which only `*` can give, aligns to the left.
        let width = take(&mut rest, &mut positional)?.unwrap_or(0);
        let left = width < 0;
        let size = |n: i64| usize::try_from(n).map_err(|_| Exc::not_lowered("this width"));
        let width = size(width.checked_abs().unwrap_or(i64::MAX))?;
        let precision = match rest.strip_prefix('.') {
            Some(after) => {
                rest = after;
                Some(size(take(&mut rest, &mut positional)?.unwrap_or(0).max(0))?)
            }
            None => None,
        };
        let kind = rest
            .chars()
            .next()
            .ok_or_else(|| Exc::new("ValueError", "incomplete format"))?;
        rest = &rest[kind.len_utf8()..];
        if kind == '%' {
            out.push('%');
            continue;
        }
        let value = match named {
            Some(name) => match crate::class::special(args, "__getitem__", &[&Value::str(name)])? {
                Some(value) => value,
                None => args
                    .with_dict(|d| d.get(&Value::str(name)).cloned())
                    .ok_or_else(|| Exc::new("KeyError", quoted(name)))?,
            },
            None => next(&mut positional)?,
        };
        let body = match kind {
            's' => str(&value)
                .chars()
                .take(precision.unwrap_or(usize::MAX))
                .collect(),
            'r' => repr(&value)
                .chars()
                .take(precision.unwrap_or(usize::MAX))
                .collect(),
            'd' | 'i' => {
                let value = match &value {
                    Value::Instance(i) if let Some(real) = i.real => Value::Float(real),
                    _ => value,
                };
                let digits = match value {
                    Value::Int(i) => i.to_string(),
                    Value::Bool(b) => u8::from(b).to_string(),
                    // An integer has no negative zero.
                    Value::Float(f) if f.is_finite() => format!("{:.0}", f.trunc() + 0.0),
                    Value::Float(f) => crate::format::str(&crate::builtins::to_int(f)?),
                    other => {
                        return Err(Exc::type_error(format!(
                            "%d format: a number is required, not {}",
                            other.type_name()
                        )));
                    }
                };
                let (sign, digits) = digits
                    .strip_prefix('-')
                    .map_or(("", &*digits), |d| ("-", d));
                format!("{sign}{digits:0>0$}", precision.unwrap_or(0))
            }
            'f' | 'F' | 'e' => number(&value, kind.to_ascii_lowercase(), precision.unwrap_or(6))?,
            // Python knows these, and flags.
            'a' | 'c' | 'E' | 'g' | 'G' | 'h' | 'l' | 'L' | 'o' | 'u' | 'x' | 'X' | '-' | '+'
            | ' ' | '#' => return Err(Exc::not_lowered(format!("the % conversion '{kind}'"))),
            _ => {
                let shown = if (' '..='~').contains(&kind) {
                    kind
                } else {
                    '?'
                };
                let (at, code) = (rest.chars().count() + 1, u32::from(kind));
                let at = template.chars().count() - at;
                return Err(Exc::new(
                    "ValueError",
                    format!("unsupported format character '{shown}' ({code:#x}) at index {at}"),
                ));
            }
        };
        let pad = width.saturating_sub(body.chars().count());
        if left {
            out.push_str(&body);
            out.push_str(&" ".repeat(pad));
        } else if zero && !matches!(kind, 's' | 'r') {
            let (sign, digits) = body.strip_prefix('-').map_or(("", &*body), |d| ("-", d));
            let _ = write!(out, "{sign}{}{digits}", "0".repeat(pad));
        } else {
            out.push_str(&" ".repeat(pad));
            out.push_str(&body);
        }
    }
    out.push_str(rest);
    let has_items = matches!(args, Value::Dict(_) | Value::FrozenDict(_))
        || crate::class::has(args, "__getitem__")?;
    if !has_items && positional.next().is_some() {
        return Err(Exc::type_error(
            "not all arguments converted during string formatting",
        ));
    }
    Ok(Value::str(out))
}
/// A value as it is read from JSON, a dictionary in the order of the text.
struct Read(Value);

impl<'de> serde::Deserialize<'de> for Read {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        from.deserialize_any(Reader).map(Read)
    }
}

struct Reader;

impl<'de> serde::de::Visitor<'de> for Reader {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::None)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Int(v))
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Value, E> {
        let v = i64::try_from(v).map_err(|_| E::custom("an integer beyond 64 bits"))?;
        Ok(Value::Int(v))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(Value::Float(v))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::str(v))
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut all: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(Read(item)) = all.next_element()? {
            out.push(item);
        }
        Ok(Value::list(out))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut all: A) -> Result<Value, A::Error> {
        let mut out = Dict::default();
        while let Some((key, Read(value))) = all.next_entry::<String, Read>()? {
            let known = out.insert(Value::str(key), value);
            known.map_err(|_| serde::de::Error::custom("a key"))?;
        }
        Ok(Value::dict(out))
    }
}

/// The integers in a JSON text. The reader makes a float of one that it has no
/// other place for.
fn integers(text: &str) -> impl Iterator<Item = &str> {
    // Every other part of a text between quotes is a string.
    let (mut quoted, mut escaped) = (false, false);
    let outside = text.split(move |c: char| {
        let part_of_number = !quoted && (c.is_ascii_alphanumeric() || "+-.".contains(c));
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = quoted,
            '"' => quoted = !quoted,
            _ => {}
        }
        !part_of_number
    });
    outside.filter(|n| {
        let digits = n.strip_prefix('-').unwrap_or(n);
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

/// `json.loads(text)`. What is no JSON, `NaN` among it, is not followed.
pub(crate) fn loads(text: &str) -> R {
    if let Some(number) = integers(text).find(|n| *n == "-0" || n.parse::<i64>().is_err()) {
        return Err(Exc::not_lowered(format!("json.loads() of {number}")));
    }
    match serde_json::from_str(text) {
        Ok(Read(value)) => Ok(value),
        Err(e) => Err(Exc::not_lowered(format!("json.loads(): {e}"))),
    }
}
