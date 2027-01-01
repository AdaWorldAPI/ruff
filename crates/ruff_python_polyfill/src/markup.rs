//! `markupsafe.Markup`: a text that is HTML already. What is put into one is
//! escaped unless it is one too, so a text that people gave never becomes a tag.

use std::rc::Rc;

use crate::call::{Args, Ctx};
use crate::value::{Dict, Exc, R, Value};

/// A text as HTML shows it, in the way of `markupsafe.escape`.
pub fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&#34;"),
            other => out.push(other),
        }
    }
    out
}

/// `Markup(value)`: the text of the value, as it is.
pub fn markup(value: Option<&Value>) -> Value {
    match value {
        None => Value::Markup("".into()),
        Some(Value::Markup(_)) => value.cloned().unwrap_or(Value::None),
        Some(Value::Str(text)) => Value::Markup(Rc::clone(text)),
        Some(other) => Value::Markup(crate::format::str(other).into()),
    }
}

/// `escape(value)`: its text with what HTML reads as markup replaced, unless
/// it is markup already.
pub fn escape(value: &Value) -> Value {
    match value {
        Value::Markup(_) => value.clone(),
        other => Value::Markup(escape_text(&crate::format::str(other)).into()),
    }
}

/// What a value is where a markup takes it in: itself for a number, which no
/// format shows with markup in it, and its escaped text otherwise.
fn taken(value: &Value) -> Value {
    match value {
        Value::Markup(text) => Value::Str(Rc::clone(text)),
        Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::None => value.clone(),
        other => Value::str(escape_text(&crate::format::str(other))),
    }
}

/// `Markup(template) % args`.
pub fn percent(template: &str, args: &Value) -> R {
    // `%r` shows the escaped text of a text and not the text of its escape.
    if shows_repr(template) {
        return Err(Exc::not_lowered("%r in a markup"));
    }
    let args = match args {
        Value::Tuple(all) => Value::tuple(all.iter().map(taken).collect()),
        Value::Dict(_) | Value::FrozenDict(_) => {
            let mut given = Dict::default();
            for (name, value) in &args.with_dict(Dict::clone).map {
                given.insert(name.0.clone(), taken(value))?;
            }
            Value::dict(given)
        }
        one => taken(one),
    };
    wrapped(crate::format::percent(template, &args)?)
}

/// Whether a `%` template has a conversion that shows the `repr` of what it
/// is given: `%r` and `%a`, also after a key, flags, a width and a precision.
fn shows_repr(template: &str) -> bool {
    let mut rest = template.chars().peekable();
    while let Some(c) = rest.next() {
        if c != '%' {
            continue;
        }
        if rest.peek() == Some(&'(') {
            // A key may have parentheses of its own, in pairs.
            let mut depth = 0;
            for c in rest.by_ref() {
                match c {
                    '(' => depth += 1,
                    ')' if depth == 1 => break,
                    ')' => depth -= 1,
                    _ => {}
                }
            }
        }
        let skipped = |c: &char| c.is_ascii_digit() || "#0- +*.hlL".contains(*c);
        while rest.next_if(skipped).is_some() {}
        if matches!(rest.next(), Some('r' | 'a')) {
            return true;
        }
    }
    false
}

/// Whether a `str.format` template converts a field or gives it a format:
/// `{!r}` and `{:>5}` work on the escaped text, which is not what markupsafe
/// escapes.
fn formats_a_field(template: &str) -> bool {
    let mut rest = template.chars().peekable();
    while let Some(c) = rest.next() {
        if c != '{' {
            continue;
        }
        if rest.next_if_eq(&'{').is_some() {
            continue;
        }
        for c in rest.by_ref() {
            match c {
                '}' => break,
                '!' | ':' => return true,
                _ => {}
            }
        }
    }
    false
}

/// A text, or texts, that came of a markup are markup.
fn wrapped(value: Value) -> R {
    Ok(match value {
        Value::Str(text) => Value::Markup(text),
        Value::List(items) => {
            let items = items.borrow().clone();
            Value::list(items.into_iter().map(wrapped).collect::<R<_>>()?)
        }
        Value::Tuple(items) => Value::tuple(items.iter().cloned().map(wrapped).collect::<R<_>>()?),
        other => other,
    })
}

/// `a + b` where one of them is a markup.
pub fn joined(left: &Value, right: &Value) -> R {
    let text = |value: &Value| match value {
        Value::Markup(text) => Ok(text.to_string()),
        Value::Str(text) => Ok(escape_text(text)),
        other => Err(Exc::type_error(format!(
            "can only concatenate str (not \"{}\") to str",
            other.type_name()
        ))),
    };
    Ok(Value::Markup((text(left)? + &text(right)?).into()))
}

/// `markup.name(...)`: what the text does, with what it is given escaped and
/// what comes of it a markup again.
pub fn method(ctx: &Ctx, text: &Rc<str>, name: &'static str, mut args: Args) -> R {
    let plain = Value::Str(Rc::clone(text));
    match name {
        "join" => {
            let [items] = &*args.pos else {
                return Err(Exc::type_error("join() takes exactly one argument"));
            };
            let items = crate::iter(items)?.collect()?;
            // Each is the text of what it is, escaped unless it is a markup.
            let text = |item: &Value| match item {
                Value::Markup(text) => Value::Str(Rc::clone(text)),
                other => Value::str(escape_text(&crate::format::str(other))),
            };
            let items = Value::list(items.iter().map(text).collect());
            wrapped(crate::methods::call(
                ctx,
                &plain,
                name,
                Args::new().pos(items),
            )?)
        }
        "format" | "replace" => {
            // markupsafe 2 looks for the escape of what is replaced and
            // markupsafe 3 for the text itself.
            if name == "replace"
                && matches!(args.pos.first(), Some(Value::Str(old)) if escape_text(old) != **old)
            {
                return Err(Exc::not_lowered("Markup.replace() of what is escaped"));
            }
            if name == "format" && formats_a_field(text) {
                return Err(Exc::not_lowered("Markup.format() of a formatted field"));
            }
            for value in args
                .pos
                .iter_mut()
                .chain(args.kw.iter_mut().map(|(_, v)| v))
            {
                *value = taken(value);
            }
            wrapped(crate::methods::call(ctx, &plain, name, args)?)
        }
        // What only reads the text, or cuts it where nothing is escaped.
        "strip" | "lstrip" | "rstrip" | "lower" | "upper" | "split" | "rsplit" | "splitlines"
        | "partition" | "rpartition" | "startswith" | "endswith" | "find" | "rfind" | "index"
        | "rindex" | "count" | "isdigit" | "isspace" | "isalpha" | "isalnum" | "removeprefix"
        | "removesuffix" => {
            let odd = |value: &Value| match value {
                Value::Str(given) => escape_text(given) != **given,
                Value::Markup(_) | Value::None | Value::Int(_) | Value::Bool(_) => false,
                _ => true,
            };
            if args
                .pos
                .iter()
                .chain(args.kw.iter().map(|(_, v)| v))
                .any(odd)
            {
                return Err(Exc::not_lowered(format!(
                    "Markup.{name}() of what is escaped"
                )));
            }
            for value in args
                .pos
                .iter_mut()
                .chain(args.kw.iter_mut().map(|(_, v)| v))
            {
                if let Value::Markup(given) = value {
                    *value = Value::Str(Rc::clone(given));
                }
            }
            wrapped(crate::methods::call(ctx, &plain, name, args)?)
        }
        // Bytes are no text any more.
        "encode" => crate::methods::call(ctx, &plain, name, args),
        _ => Err(Exc::not_lowered(format!("Markup.{name}()"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::MemoryHost;

    #[test]
    fn what_a_markup_takes_in_is_escaped() {
        let ctx = Ctx::new(Rc::new(MemoryHost::default()), &[], 12);
        let shown = |value: R| crate::format::repr(&value.unwrap());
        let given = Value::tuple(vec![
            Value::str("<b> & 'x'"),
            markup(Some(&Value::str("<i>"))),
            Value::Int(3),
        ]);
        assert_eq!(
            shown(percent("<p>%s %s %d%%</p>", &given)),
            "Markup('<p>&lt;b&gt; &amp; &#39;x&#39; <i> 3%</p>')"
        );
        assert_eq!(shown(Ok(escape(&Value::str("a\"b")))), "Markup('a&#34;b')");
        let safe = escape(&Value::str("<"));
        assert_eq!(shown(Ok(escape(&safe))), "Markup('&lt;')");
        assert_eq!(shown(joined(&safe, &Value::str(">"))), "Markup('&lt;&gt;')");
        assert_eq!(shown(joined(&Value::str(">"), &safe)), "Markup('&gt;&lt;')");
        assert_eq!(
            &*joined(&safe, &Value::Int(1)).unwrap_err().kind,
            "TypeError"
        );
        let items = Value::list(vec![Value::str("<"), safe.clone()]);
        let glue: Rc<str> = ", ".into();
        assert_eq!(
            shown(method(&ctx, &glue, "join", Args::new().pos(items))),
            "Markup('&lt;, &lt;')"
        );
        let padded: Rc<str> = " <p> ".into();
        assert_eq!(
            shown(method(&ctx, &padded, "strip", Args::new())),
            "Markup('<p>')"
        );
        let refused = method(&ctx, &padded, "strip", Args::new().pos(Value::str("<")));
        assert_eq!(&*refused.unwrap_err().kind, "NotLoweredError");
        for template in ["%r", "%5r", "%.3r", "%-5.3r", "%a"] {
            let refused = percent(template, &Value::str("a"));
            assert_eq!(&*refused.unwrap_err().kind, "NotLoweredError", "{template}");
        }
        let named = Value::dict(Dict::default());
        let refused = percent("%(v)r", &named);
        assert_eq!(&*refused.unwrap_err().kind, "NotLoweredError");
        assert_eq!(
            shown(percent("%%r %s", &Value::str("<"))),
            "Markup('%r &lt;')"
        );
        // Everything that is joined is a text, also what is none.
        let items = Value::list(vec![Value::Int(1), Value::None, Value::str("<")]);
        assert_eq!(
            shown(method(&ctx, &glue, "join", Args::new().pos(items))),
            "Markup('1, None, &lt;')"
        );
        let plain: Rc<str> = "{} {{!}}".into();
        assert_eq!(
            shown(method(
                &ctx,
                &plain,
                "format",
                Args::new().pos(Value::str("<"))
            )),
            "Markup('&lt; {!}')"
        );
        for template in ["{!r}", "{:.1}", "{0!s:>3}"] {
            let template: Rc<str> = template.into();
            let refused = method(&ctx, &template, "format", Args::new().pos(Value::str("<")));
            assert_eq!(&*refused.unwrap_err().kind, "NotLoweredError");
        }
        // A markup is the text that it has.
        assert!(safe.py_eq(&Value::str("&lt;")) && Value::str("&lt;").py_eq(&safe));
        assert!(safe.truthy() && !markup(None).truthy());
    }
}
