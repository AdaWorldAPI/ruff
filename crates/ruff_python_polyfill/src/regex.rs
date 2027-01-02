//! Python's `re`.
//!
//! Patterns run on `fancy-regex`, which tries alternatives in Python's order.
//! What the two spell differently is translated first; a pattern it does not
//! take is an error, never another meaning. Of the flags only `re.I`, `re.S`
//! and `re.X` are supported, and only when a pattern is compiled. Unlike Python,
//! the engine can go back into a positive lookahead, which shows when a group is
//! set in one and referred to after it.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use fancy_regex::Regex;

use crate::call::{Args, Ctx, Params, call as call_value};
use crate::value::{Dict, Exc, R, Value};

pub(crate) const IGNORECASE: i64 = 2;
pub(crate) const DOTALL: i64 = 16;
pub(crate) const VERBOSE: i64 = 64;

/// Where a match has to lie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Anchor {
    Anywhere,
    Start,
    Whole,
    /// Where the search starts: one that is not empty, or else an empty one, so
    /// that nothing after it is looked at.
    Longer,
}

/// A match, with byte positions.
pub struct Match {
    text: Rc<str>,
    groups: Vec<Option<(usize, usize)>>,
    regex: Arc<Regex>,
}

/// A pattern of `re.X` without its spaces and comments, which count only in a
/// class of characters or after a backslash.
fn terse(pattern: &str) -> R<String> {
    // Between the numbers of a repetition a space makes it a plain text.
    let in_repetition = |out: &str| {
        let (before, numbers) = out.rsplit_once('{')?;
        let open = numbers.bytes().all(|b| b.is_ascii_digit() || b == b',');
        (open && !before.ends_with('\\')).then_some(())
    };
    let mut out = String::new();
    let mut chars = pattern.chars().peekable();
    // Whether in a class, and whether after the number of a group.
    let (mut class, mut number) = (false, false);
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                let escaped = chars.next();
                out.extend(escaped);
                number = escaped.is_some_and(|c| c.is_ascii_digit());
                continue;
            }
            '[' if !class => {
                class = true;
                out.push(c);
                out.extend(chars.next_if_eq(&'^'));
                out.extend(chars.next_if_eq(&']'));
            }
            ']' if class => {
                class = false;
                out.push(c);
            }
            ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' | '#' if !class => {
                if c == '#' && out.ends_with("(?") {
                    // A comment that is a group of its own.
                    out.truncate(out.len() - 2);
                    chars.by_ref().find(|c| *c == ')');
                } else if c == '#' {
                    chars.by_ref().find(|c| *c == '\n');
                } else if in_repetition(&out).is_some() {
                    return Err(Exc::not_lowered("a space after a brace of a pattern"));
                }
                if number && chars.peek().is_some_and(char::is_ascii_digit) {
                    return Err(Exc::not_lowered("a digit after the number of a group"));
                }
                // What follows may still be a space.
                continue;
            }
            c => {
                out.push(c);
                number &= c.is_ascii_digit();
                continue;
            }
        }
        number = false;
    }
    Ok(out)
}

/// Whether a group turns `re.X` on or off, for which the engine has other
/// rules.
fn switches_spaces(pattern: &str) -> bool {
    pattern.split("(?").skip(1).any(|group| {
        let flags = group.split(|c: char| !(c.is_ascii_alphabetic() || c == '-'));
        let flags = flags
            .take(1)
            .filter(|f| group[f.len()..].starts_with([':', ')']));
        flags.into_iter().any(|flags| flags.contains('x'))
    })
}

/// Python's spelling of a pattern in that of `fancy-regex`.
fn translated(pattern: &str) -> String {
    let mut out = String::new();
    let mut chars = pattern.chars().peekable();
    let mut class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('w') if class => out.push_str(r"\p{L}\p{N}_"),
                Some('w') => out.push_str(r"[\p{L}\p{N}_]"),
                Some('W') => out.push_str(r"[^\p{L}\p{N}_]"),
                Some('s') if class => out.push_str(r"\s\x1c-\x1f"),
                Some('s') => out.push_str(r"[\s\x1c-\x1f]"),
                Some('S') => out.push_str(r"[^\s\x1c-\x1f]"),
                Some('Z') => out.push_str(r"\z"),
                Some(c) => out.extend(['\\', c]),
                None => out.push('\\'),
            },
            '[' if class => out.push_str(r"\["),
            // Where Python would only warn, the other reads a set operation.
            '&' | '~' | '-' if class && chars.peek() == Some(&c) => out.extend(['\\', c]),
            '[' => {
                class = true;
                out.push('[');
                if chars.next_if_eq(&'^').is_some() {
                    out.push('^');
                }
                if chars.next_if_eq(&']').is_some() {
                    out.push_str(r"\]");
                }
            }
            ']' if class => {
                class = false;
                out.push(']');
            }
            // Whether a group took part: `(?(name)` is a pattern of its own for the other.
            '(' if !class && chars.clone().take(2).eq("?(".chars()) => {
                out.push_str("(?(");
                let group: String = chars.by_ref().skip(2).take_while(|c| *c != ')').collect();
                if group.bytes().all(|c| c.is_ascii_digit()) {
                    out.push_str(&group);
                } else {
                    out.extend(["<", group.as_str(), ">"]);
                }
                out.push(')');
            }
            // Also before the newline that ends the text.
            '$' if !class => out.push_str(r"(?=\n?\z)"),
            c => out.push(c),
        }
    }
    out
}

/// How many compiled patterns are kept, as many as Python keeps.
const KEPT: usize = 512;

/// A pattern, compiled once for all threads: a program may run each piece of its
/// work in a thread of its own.
fn compiled(pattern: &str, anchor: Anchor) -> R<Arc<Regex>> {
    type Known = Mutex<Option<HashMap<(String, Anchor), Arc<Regex>>>>;
    static KNOWN: Known = Mutex::new(None);
    // Nothing is left half done where a thread stops.
    let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let key = (pattern.to_owned(), anchor);
    if let Some(regex) = known().as_ref().and_then(|known| known.get(&key)) {
        return Ok(Arc::clone(regex));
    }
    if switches_spaces(pattern) {
        return Err(Exc::not_lowered(format!("the spaces of {pattern:?}")));
    }
    let own = translated(pattern);
    let regex = Regex::new(&match anchor {
        Anchor::Anywhere => own,
        Anchor::Start => format!(r"\A(?:{own})"),
        Anchor::Whole => format!(r"\A(?:{own})\z"),
        Anchor::Longer => format!(r"\G(?:{own})(?!\G)|\G"),
    });
    let regex = Arc::new(regex.map_err(|e| Exc::not_lowered(format!("re of {pattern:?}: {e}")))?);
    let mut known = known();
    let known = known.get_or_insert_default();
    if known.len() >= KEPT {
        known.clear();
    }
    known.insert(key, Arc::clone(&regex));
    Ok(regex)
}

impl Match {
    fn find(pattern: &str, anchor: Anchor, text: &Rc<str>, from: usize) -> R<Option<Self>> {
        let regex = compiled(pattern, anchor)?;
        let found = regex
            .captures_from_pos(text, from)
            .map_err(|e| Exc::not_lowered(format!("re of {pattern:?}: {e}")))?;
        let groups = found.map(|found| {
            (0..regex.captures_len())
                .map(|i| found.get(i).map(|m| (m.start(), m.end())))
                .collect()
        });
        Ok(groups.map(|groups| Self {
            text: Rc::clone(text),
            groups,
            regex,
        }))
    }

    /// Every match, one after the other. After an empty one comes one of
    /// characters at the same place, or else the search goes on at the next.
    fn all(pattern: &str, text: &Rc<str>) -> R<Vec<Self>> {
        let mut out: Vec<Self> = Vec::new();
        loop {
            let (start, end) = out.last().map_or((0, 0), Self::span);
            let found = if out.is_empty() || start < end {
                Self::find(pattern, Anchor::Anywhere, text, end)?
            } else {
                let longer = Self::find(pattern, Anchor::Longer, text, end)?;
                let longer = longer.filter(|m| m.span().1 > end);
                match (longer, text[end..].chars().next()) {
                    (None, Some(c)) => {
                        Self::find(pattern, Anchor::Anywhere, text, end + c.len_utf8())?
                    }
                    (found, _) => found,
                }
            };
            match found {
                Some(found) => out.push(found),
                None => return Ok(out),
            }
        }
    }

    fn span(&self) -> (usize, usize) {
        self.groups[0].unwrap_or_default()
    }

    fn slice(&self, group: usize, default: &Value) -> Value {
        self.groups[group].map_or_else(
            || default.clone(),
            |(start, end)| Value::str(&self.text[start..end]),
        )
    }

    /// The number of a group from its number or name.
    fn number(&self, group: &Value) -> R<usize> {
        let number = match group {
            Value::Int(i) => usize::try_from(*i).ok(),
            Value::Str(name) => self
                .regex
                .capture_names()
                .position(|known| known == Some(&**name)),
            _ => None,
        };
        number
            .filter(|n| *n < self.groups.len())
            .ok_or_else(|| Exc::new("IndexError", "no such group"))
    }

    pub(crate) fn group(&self, group: &Value) -> R {
        Ok(self.slice(self.number(group)?, &Value::None))
    }

    /// A position in characters, or -1 for a group that took no part.
    fn position(&self, group: Option<Value>, end: bool) -> R {
        let group = self.number(&group.unwrap_or(Value::Int(0)))?;
        let Some(span) = self.groups[group] else {
            return Ok(Value::Int(-1));
        };
        let at = if end { span.1 } else { span.0 };
        let chars = self.text[..at].chars().count();
        i64::try_from(chars)
            .map(Value::Int)
            .map_err(|_| Exc::not_lowered("a position"))
    }

    pub(crate) fn call(&self, name: &'static str, p: &mut Params) -> R<Option<Value>> {
        Ok(Some(match name {
            "group" => {
                let wanted = crate::iter(&p.varargs())?.collect()?;
                let mut parts = wanted
                    .iter()
                    .map(|g| self.group(g))
                    .collect::<R<Vec<_>>>()?;
                match parts.len() {
                    0 => self.slice(0, &Value::None),
                    1 => parts.remove(0),
                    _ => Value::tuple(parts),
                }
            }
            "groups" => {
                let default = p.optional("default")?.unwrap_or(Value::None);
                let groups = 1..self.groups.len();
                Value::tuple(groups.map(|i| self.slice(i, &default)).collect())
            }
            "groupdict" => {
                let default = p.optional("default")?.unwrap_or(Value::None);
                let mut out = Dict::default();
                for (i, name) in self.regex.capture_names().enumerate() {
                    if let Some(name) = name {
                        out.insert(Value::str(name), self.slice(i, &default))?;
                    }
                }
                Value::dict(out)
            }
            "start" | "end" => {
                let group = p.optional("group")?;
                self.position(group, name == "end")?
            }
            _ => return Ok(None),
        }))
    }
}

/// The text of a pattern, given as such or compiled.
fn pattern(value: &Value) -> R<Rc<str>> {
    match value {
        Value::Str(s) | Value::Pattern(s) => Ok(Rc::clone(s)),
        _ => Err(Exc::type_error(
            "first argument must be string or compiled pattern",
        )),
    }
}

fn text(value: &Value) -> R<Rc<str>> {
    match value {
        Value::Str(s) | Value::Markup(s) => Ok(Rc::clone(s)),
        other => Err(Exc::type_error(format!(
            "expected string or bytes-like object, got '{}'",
            other.type_name()
        ))),
    }
}

/// `re.sub` of bytes, each of which is looked at as the character of its number.
/// A class such as `\w` has only ASCII in it there, and an escape or a group with
/// flags is not taken.
fn in_bytes(ctx: &Ctx, name: &str, pattern: &[u8], p: &mut Params) -> R {
    let chars = |bytes: &[u8]| -> String { bytes.iter().map(|b| char::from(*b)).collect() };
    let pattern = chars(pattern);
    if name != "sub" || pattern.contains('\\') || pattern.contains("(?") {
        return Err(Exc::not_lowered(format!(
            "re.{name}() of the bytes {pattern:?}"
        )));
    }
    let (by, whole) = (p.required("repl")?, p.required("string")?);
    let (by, whole) = match (&by, &whole) {
        (Value::Bytes(by), Value::Bytes(whole)) => (chars(by), chars(whole)),
        (_, Value::Str(_) | Value::Markup(_)) => {
            let why = "cannot use a bytes pattern on a string-like object";
            return Err(Exc::type_error(why));
        }
        _ => return Err(Exc::not_lowered("this replacement in bytes")),
    };
    let mut args = Args::new().pos(Value::str(by)).pos(Value::str(whole));
    if let Some(count) = p.optional("count")? {
        args = args.pos(count);
    }
    let done = method(ctx, &pattern, name, &mut Params::new("sub", args))?;
    let Some(Value::Str(done)) = done else {
        return Err(Exc::not_lowered("this replacement in bytes"));
    };
    // Each is one of those that were put in.
    let bytes = done.chars().map(|c| u8::try_from(c).unwrap_or(b'?'));
    Ok(Value::Bytes(bytes.collect()))
}

/// A function of `re`; `None` when it is none of them.
pub(crate) fn function(ctx: &Ctx, name: &str, p: &mut Params) -> R<Option<Value>> {
    let Some(name) = name.strip_prefix("re.") else {
        return Ok(None);
    };
    let given = p.required("pattern")?;
    if let Value::Bytes(given) = &given {
        return in_bytes(ctx, name, given, p).map(Some);
    }
    let given = pattern(&given)?;
    if name == "escape" {
        let special = |c| "()[]{}?*+-|^$\\.&~# \t\n\r\x0b\x0c".contains(c);
        let mut out = String::new();
        for c in given.chars() {
            if special(c) {
                out.push('\\');
            }
            out.push(c);
        }
        return Ok(Some(Value::str(&*out)));
    }
    if name == "compile" {
        let given = match (p.optional("flags")?, &given) {
            (None | Some(Value::Int(0)), given) => Rc::clone(given),
            (Some(Value::Int(flags)), given) if flags & !(IGNORECASE | DOTALL | VERBOSE) == 0 => {
                let ignore = if flags & IGNORECASE == 0 { "" } else { "i" };
                let dots = if flags & DOTALL == 0 { "" } else { "s" };
                let given = match flags & VERBOSE {
                    0 => given.to_string(),
                    _ => terse(given)?,
                };
                match flags & (IGNORECASE | DOTALL) {
                    0 => given.into(),
                    _ => format!("(?{ignore}{dots}){given}").into(),
                }
            }
            _ => return Err(Exc::not_lowered("these flags of a pattern")),
        };
        compiled(&given, Anchor::Anywhere)?;
        return Ok(Some(Value::Pattern(given)));
    }
    method(ctx, &given, name, p)
}

/// A method of a compiled pattern.
pub(crate) fn method(ctx: &Ctx, given: &str, name: &str, p: &mut Params) -> R<Option<Value>> {
    let one = |p: &mut Params, anchor| {
        let found = Match::find(given, anchor, &text(&p.required("string")?)?, 0)?;
        Ok(found.map_or(Value::None, |found| Value::Match(Rc::new(found))))
    };
    Ok(Some(match name {
        "match" => one(p, Anchor::Start)?,
        "fullmatch" => one(p, Anchor::Whole)?,
        "search" => one(p, Anchor::Anywhere)?,
        "findall" => {
            let found = Match::all(given, &text(&p.required("string")?)?)?;
            let empty = Value::str("");
            let part = |m: Match| match m.groups.len() {
                n @ 1..=2 => m.slice(n - 1, &empty),
                n => Value::tuple((1..n).map(|i| m.slice(i, &empty)).collect()),
            };
            Value::list(found.into_iter().map(part).collect())
        }
        // Python looks for each when it is asked for, which nobody can tell: a
        // text does not change.
        "finditer" => {
            let found = Match::all(given, &text(&p.required("string")?)?)?;
            let found = found.into_iter().map(|m| Value::Match(Rc::new(m)));
            crate::iter::generator(found.collect())
        }
        "split" => {
            let whole = text(&p.required("string")?)?;
            let most = match p.optional("maxsplit")? {
                None | Some(Value::Int(0)) => usize::MAX,
                Some(Value::Int(n)) => usize::try_from(n).unwrap_or(0),
                _ => return Err(Exc::type_error("maxsplit must be an integer")),
            };
            let (mut out, mut done) = (Vec::new(), 0);
            for found in Match::all(given, &whole)?.into_iter().take(most) {
                let (start, end) = found.span();
                out.push(Value::str(&whole[done..start]));
                out.extend((1..found.groups.len()).map(|i| found.slice(i, &Value::None)));
                done = end;
            }
            out.push(Value::str(&whole[done..]));
            Value::list(out)
        }
        "sub" => {
            let by = p.required("repl")?;
            let whole = text(&p.required("string")?)?;
            let count = match p.optional("count")? {
                None | Some(Value::Int(0)) => usize::MAX,
                Some(Value::Int(n)) => usize::try_from(n).unwrap_or(0),
                _ => return Err(Exc::type_error("count must be an integer")),
            };
            // A replacement is read before anything is looked for.
            let pieces = match &by {
                Value::Str(by) if by.contains('\\') => {
                    Some(template(by, &*compiled(given, Anchor::Anywhere)?)?)
                }
                _ => None,
            };
            let (mut out, mut done) = (String::new(), 0);
            for found in Match::all(given, &whole)?.into_iter().take(count) {
                let (start, end) = found.span();
                out.push_str(&whole[done..start]);
                done = end;
                if let Some(pieces) = &pieces {
                    for piece in pieces {
                        match piece {
                            Piece::Text(text) => out.push_str(text),
                            Piece::Group(group) => {
                                if let Some((start, end)) = found.groups[*group] {
                                    out.push_str(&found.text[start..end]);
                                }
                            }
                        }
                    }
                    continue;
                }
                out.push_str(&match &by {
                    Value::Str(by) => Rc::clone(by),
                    by => {
                        let found = Value::Match(Rc::new(found));
                        text(&call_value(ctx, by, Args::new().pos(found))?)?
                    }
                });
            }
            out.push_str(&whole[done..]);
            Value::str(out)
        }
        _ => return Ok(None),
    }))
}

/// A piece of a replacement as `re.sub` writes it.
enum Piece {
    Text(String),
    Group(usize),
}

/// A replacement as `re.sub` reads it, once for all matches: `\\g<group>`
/// and `\\1` are what a group matched, and an escape is its character.
fn template(template: &str, regex: &Regex) -> R<Vec<Piece>> {
    let error = |what: String| Exc::new("re.error", what);
    let known = |number: usize| -> R<Piece> {
        if number < regex.captures_len() {
            Ok(Piece::Group(number))
        } else {
            Err(error(format!("invalid group reference {number}")))
        }
    };
    let octal = |c: char| c.to_digit(8);
    let mut out = vec![Piece::Text(String::new())];
    let push = |out: &mut Vec<Piece>, c: char| match out.last_mut() {
        Some(Piece::Text(text)) => text.push(c),
        _ => out.push(Piece::Text(c.to_string())),
    };
    let chars: Vec<char> = template.chars().collect();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        at += 1;
        if c != '\\' {
            push(&mut out, c);
            continue;
        }
        let Some(&escaped) = chars.get(at) else {
            return Err(error("bad escape (end of pattern)".to_string()));
        };
        at += 1;
        match escaped {
            'g' => {
                if chars.get(at) != Some(&'<') {
                    return Err(error("missing <".to_string()));
                }
                at += 1;
                let Some(length) = chars[at..].iter().position(|c| *c == '>') else {
                    return Err(error("missing >, unterminated name".to_string()));
                };
                let name: String = chars[at..at + length].iter().collect();
                at += length + 1;
                if name.is_empty() {
                    return Err(error("missing group name".to_string()));
                }
                let bad = || error(format!("bad character in group name '{name}'"));
                if name.bytes().all(|b| b.is_ascii_digit()) {
                    // More digits than a number holds name no group either.
                    let number = name.parse::<usize>().unwrap_or(usize::MAX);
                    out.push(known(number)?);
                    continue;
                }
                let mut letters = name.chars();
                let starts = letters
                    .next()
                    .is_some_and(|c| c == '_' || unicode_ident::is_xid_start(c));
                if !starts || !letters.all(unicode_ident::is_xid_continue) {
                    return Err(bad());
                }
                let number = regex
                    .capture_names()
                    .position(|group| group == Some(&*name))
                    .ok_or_else(|| {
                        Exc::new("IndexError", format!("unknown group name '{name}'"))
                    })?;
                out.push(Piece::Group(number));
            }
            '0' => {
                // Up to two more digits of an octal number.
                let mut code = 0;
                for _ in 0..2 {
                    let Some(digit) = chars.get(at).copied().and_then(octal) else {
                        break;
                    };
                    code = code * 8 + digit;
                    at += 1;
                }
                push(&mut out, char::from_u32(code).unwrap_or('\0'));
            }
            first @ '1'..='9' => {
                let digit = |at: usize| chars.get(at).and_then(|c| c.to_digit(10));
                let mut number = first.to_digit(10).unwrap_or(0);
                if let Some(second) = digit(at) {
                    // Three octal digits are a character, not a group.
                    if let (Some(a), Some(b), Some(c)) = (
                        octal(first),
                        chars.get(at).copied().and_then(octal),
                        chars.get(at + 1).copied().and_then(octal),
                    ) {
                        let code = a * 64 + b * 8 + c;
                        if code > 0o377 {
                            return Err(error(format!(
                                "octal escape value \\{first}{b}{c} outside of range 0-0o377"
                            )));
                        }
                        at += 2;
                        push(&mut out, char::from_u32(code).unwrap_or('\0'));
                        continue;
                    }
                    number = number * 10 + second;
                    at += 1;
                }
                out.push(known(number as usize)?);
            }
            'a' => push(&mut out, '\x07'),
            'b' => push(&mut out, '\x08'),
            'f' => push(&mut out, '\x0c'),
            'n' => push(&mut out, '\n'),
            'r' => push(&mut out, '\r'),
            't' => push(&mut out, '\t'),
            'v' => push(&mut out, '\x0b'),
            '\\' => push(&mut out, '\\'),
            other if other.is_ascii_alphabetic() => {
                return Err(error(format!("bad escape \\{other}")));
            }
            other => {
                push(&mut out, '\\');
                push(&mut out, other);
            }
        }
    }
    Ok(out)
}
