//! Texts for people: `_(source, ...)` and `env._(source, ...)`, in the language
//! that Odoo finds for them. The host has the translations.

use std::rc::Rc;

use crate::call::{Args, Ctx};
use crate::value::{Dict, Env, Exc, R, Value};

const ENGLISH: &str = "en_US";

fn language(context: &Dict) -> Option<Rc<str>> {
    match context.get(&Value::str("lang")) {
        Some(Value::Str(lang)) if !lang.is_empty() => Some(Rc::clone(lang)),
        _ => None,
    }
}

/// `_(source, ...)` in a function of `module`: in the language of the caller's
/// `context`, of the one in its `kwargs`, of its `self`, or of the user. A local
/// that the caller does not have is unbound. The locals are what they are after
/// the arguments, which may change them.
pub fn told(ctx: &Ctx, module: &str, args: Args, [context, kwargs, own]: [Value; 3]) -> R {
    let of = |context: &Value| match context {
        Value::Dict(d) => language(&d.borrow()),
        Value::FrozenDict(d) => language(d),
        _ => None,
    };
    let inner = match &kwargs {
        Value::Dict(d) => d.borrow().get(&Value::str("context")).cloned(),
        _ => None,
    };
    let found = of(&context).or_else(|| inner.as_ref().and_then(of));
    let found = match (found, &own) {
        (None, Value::Records(r)) => language(&r.env.context),
        (None, Value::Instance(_)) => match crate::class::attr(ctx, &own, "env") {
            Ok(Some(Value::Env(env))) => language(&env.context),
            // `getattr(self, 'env', None)`.
            Err(e) if &*e.kind != "AttributeError" => return Err(e),
            _ => None,
        },
        (found, _) => found,
    };
    let found = match found {
        None => ctx.host.language()?,
        found => found,
    };
    text(ctx, module, found.as_deref().unwrap_or(ENGLISH), args)
}

/// For code compiled before there was [`told`].
pub fn here(ctx: &Ctx, module: &str, locals: [Value; 3], args: Args) -> R {
    told(ctx, module, args, locals)
}

/// `of._(source, ...)` in a function of `module`, where `of` is an environment
/// or an object that has a method of the name.
pub fn by(ctx: &Ctx, module: &str, of: &Value, args: Args) -> R {
    let Value::Env(env) = of else {
        return crate::ops::call_method(ctx, of, "_", args);
    };
    let env: &Env = env;
    let language = language(&env.context);
    text(ctx, module, language.as_deref().unwrap_or(ENGLISH), args)
}

/// Odoo's `get_translated_module` of a name: the addon that a module is of,
/// and `base` for what is in none.
pub(crate) fn module(name: &Value) -> R<Rc<str>> {
    let Value::Str(name) = name else {
        return Err(Exc::not_lowered("the module of a frame"));
    };
    Ok(match name.strip_prefix("odoo.addons.") {
        Some(rest) => rest.split('.').next().unwrap_or_default().into(),
        None if name.contains('.') || name.is_empty() => "base".into(),
        None => Rc::clone(name),
    })
}

/// Odoo's `_get_translation_source`: the module and the language of a text.
/// Without a language Odoo looks at the locals of a caller, which nothing here
/// keeps, so it is the language of the user, and then the default one.
pub(crate) fn source(
    ctx: &Ctx,
    of: Option<Value>,
    language: Option<Value>,
    default: Option<Value>,
) -> R {
    let language = match language {
        Some(language) => Some(language),
        None => ctx.host.language()?.map(Value::Str).or(default),
    };
    let base = || Value::str("base");
    Ok(Value::tuple(match language {
        Some(language) if !language.py_eq(&Value::str(ENGLISH)) => {
            let of = of.map_or_else(|| Ok(base()), |of| module(&of).map(Value::Str))?;
            vec![of, language]
        }
        _ => vec![of.unwrap_or_else(base), Value::str(ENGLISH)],
    }))
}

/// Odoo's `get_translation`: a term of an addon in a language, formatted with a
/// tuple or a dictionary of arguments.
pub(crate) fn formatted(ctx: &Ctx, addon: &Value, language: &Value, term: Value, of: &Value) -> R {
    let (Value::Str(addon), Value::Str(language)) = (addon, language) else {
        return Err(Exc::type_error("a module and a language are names"));
    };
    if language.is_empty() {
        return Err(Exc::new(
            "AssertionError",
            "missing language for translation",
        ));
    }
    let mut args = Args::new().pos(term);
    match of {
        Value::Tuple(all) => args.pos.extend(all.iter().cloned()),
        Value::Dict(_) | Value::FrozenDict(_) => {
            for (name, value) in &of.with_dict(Dict::clone).map {
                let Value::Str(name) = &name.0 else {
                    return Err(Exc::type_error("an argument of a text has a name"));
                };
                args.kw.push((Rc::clone(name), value.clone()));
            }
        }
        other if !other.truthy() => {}
        _ => return Err(Exc::type_error("a text has a tuple or a dict of arguments")),
    }
    // The host knows a module by its full name.
    let of_addon = match &**addon {
        "base" => "base".to_owned(),
        addon => format!("odoo.addons.{addon}"),
    };
    text(ctx, &of_addon, language, args)
}

/// The term of a module in a language, with its arguments.
pub(crate) fn text(ctx: &Ctx, module: &str, language: &str, args: Args) -> R {
    let mut args = args;
    // It has no name, so an argument of the text may be called `source`.
    let source = (!args.pos.is_empty()).then(|| args.pos.remove(0));
    let Some(Value::Str(source)) = source else {
        return Err(Exc::type_error("the source term must be a string"));
    };
    let mut p = crate::call::Params::new("_", args);
    let (pos, kw) = (p.varargs(), p.kwargs()?);
    let term: Option<Rc<str>> = match language {
        ENGLISH => None,
        _ => ctx.host.translation(module, language, &source)?,
    };
    // A list is written as people do.
    let shown = |value: &Value| match value {
        Value::Str(_) | Value::Markup(_) => Ok(value.clone()),
        value if crate::iter::is_iterable(value) => {
            let args = Args::new().pos(Value::None).pos(value.clone());
            let args = args.kw("lang_code", Value::str(language));
            ctx.host.function(ctx, "odoo.tools.format_list", args)
        }
        value => Ok(value.clone()),
    };
    let given = if kw.truthy() {
        let mut given = Dict::default();
        for (name, value) in &kw.with_dict(Dict::clone).map {
            given.insert(name.0.clone(), shown(value)?)?;
        }
        Value::dict(given)
    } else if let Value::Tuple(all) = &pos
        && !all.is_empty()
    {
        Value::tuple(all.iter().map(shown).collect::<R<_>>()?)
    } else {
        return Ok(Value::Str(term.unwrap_or(source)));
    };
    // With a markup among what it is given, the term is escaped and what
    // comes of it is a markup.
    let safe = match &given {
        Value::Tuple(all) => all.iter().any(|v| matches!(v, Value::Markup(_))),
        given => given.with_dict(|d| d.map.values().any(|v| matches!(v, Value::Markup(_)))),
    };
    let format = |template: &str| {
        if safe {
            crate::markup::percent(&crate::markup::escape_text(template), &given)
        } else {
            crate::format::percent(template, &given)
        }
    };
    if let Some(term) = term {
        match format(&term) {
            // A bad translation does not take the message away.
            Err(e) if matches!(&*e.kind, "TypeError" | "ValueError" | "KeyError") => {}
            done => return done,
        }
    }
    format(&source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::{Bind, Class, Member, Root};
    use crate::format::{repr, str};
    use crate::host::{FieldType, Host};
    use crate::value::Records;

    const fn class(name: &'static [&'static str; 1], members: &'static [Member]) -> Class {
        Class {
            name: name[0],
            mro: name,
            root: Root::Object,
            members,
            missing: &[],
            items: &[],
        }
    }

    /// The `env` of the last two is an error of this kind.
    static HELPERS: &[Class] = &[
        class(&["m.Helper"], &[]),
        class(
            &["m.Without"],
            &[Member {
                name: "env",
                bind: Bind::Property,
                f: |_, _| Err(Exc::new("AttributeError", "env")),
            }],
        ),
        class(
            &["m.Wrong"],
            &[Member {
                name: "env",
                bind: Bind::Property,
                f: |_, _| Err(Exc::new("ValueError", "env")),
            }],
        ),
    ];

    /// It has one Dutch text, and its user reads what it says.
    struct Texts(Option<&'static str>);

    impl Host for Texts {
        fn field_type(&self, _: &str, _: &str) -> Option<FieldType> {
            None
        }

        fn field(&self, _: &Ctx, _: &Records, name: &str) -> R {
            Err(Exc::not_lowered(name))
        }

        fn language(&self) -> R<Option<Rc<str>>> {
            Ok(self.0.map(Rc::from))
        }

        fn translation(&self, module: &str, language: &str, term: &str) -> R<Option<Rc<str>>> {
            Ok(match (module, language, term) {
                ("m", "nl", "%s of %s") => Some("%s van %s".into()),
                ("m", "nl", "for %(who)s") => Some("voor %(wie)s".into()),
                ("m", "nl", "%s") => Some("%q".into()),
                ("m", "nl", "All") => Some("Alles".into()),
                _ => None,
            })
        }

        fn function(&self, _: &Ctx, name: &str, args: Args) -> R {
            assert_eq!(name, "odoo.tools.format_list");
            let of = args
                .kw
                .iter()
                .map(|(name, value)| format!("{name}={}", str(value)));
            let of = of.collect::<Vec<_>>().join(",");
            Ok(Value::str(format!("<{} {of}>", repr(&args.pos[1]))))
        }
    }

    fn context(lang: &str) -> Value {
        let mut context = Dict::default();
        context
            .insert(Value::str("lang"), Value::str(lang))
            .unwrap();
        Value::dict(context)
    }

    fn env(lang: &str) -> Rc<Env> {
        Rc::new(Env {
            context: Rc::new(context(lang).with_dict(Dict::clone)),
            ..Env::default()
        })
    }

    #[test]
    fn a_term_is_in_the_language_of_an_environment() {
        let ctx = Ctx::new(Rc::new(Texts(Some("nl"))), &[], 12);
        let term =
            |module, lang, args| str(&by(&ctx, module, &Value::Env(env(lang)), args).unwrap());
        let two = || {
            let args = Args::new().pos(Value::str("%s of %s"));
            args.pos(Value::Int(1)).pos(Value::Int(2))
        };
        assert_eq!(term("m", "nl", two()), "1 van 2");
        // Without a translation, and in another module.
        assert_eq!(term("m", "fr", two()), "1 of 2");
        assert_eq!(term("other", "nl", two()), "1 of 2");
        // The user is not asked.
        assert_eq!(term("m", "", two()), "1 of 2");
        // A translation that names something else does not take it away.
        let args = Args::new()
            .pos(Value::str("for %(who)s"))
            .kw("who", Value::str("you"));
        assert_eq!(term("m", "nl", args), "for you");
        // Nor does one with a conversion that there is not.
        let args = Args::new().pos(Value::str("%s")).pos(Value::Int(3));
        assert_eq!(term("m", "nl", args), "3");
        // Without arguments nothing is formatted.
        let args = Args::new().pos(Value::str("100 % sure"));
        assert_eq!(term("m", "nl", args), "100 % sure");
        let args = Args::new().pos(Value::str("%s"));
        let args = args.pos(Value::list(vec![Value::Int(1), Value::Int(2)]));
        assert_eq!(term("m", "nl", args), "<[1, 2] lang_code=nl>");
    }

    #[test]
    fn a_function_finds_the_language_among_its_locals() {
        let term = |user, locals| {
            let ctx = Ctx::new(Rc::new(Texts(user)), &[], 12).with_classes(HELPERS);
            str(&told(&ctx, "m", Args::new().pos(Value::str("All")), locals).unwrap())
        };
        let none = || Value::Unbound;
        let own = |lang| {
            Value::Records(Rc::new(Records {
                model: "m".into(),
                ids: Rc::new([]),
                env: env(lang),
                place: crate::codebook::Place::default(),
            }))
        };
        assert_eq!(term(None, [none(), none(), none()]), "All");
        assert_eq!(term(Some("nl"), [none(), none(), none()]), "Alles");
        assert_eq!(term(None, [none(), none(), own("nl")]), "Alles");
        assert_eq!(term(Some("nl"), [none(), none(), own("en_US")]), "All");
        assert_eq!(term(None, [context("nl"), none(), own("en_US")]), "Alles");
        // Any object may have an environment.
        let ctx = Ctx::new(Rc::new(Texts(None)), &[], 12).with_classes(HELPERS);
        let helper = |env: Option<Value>| {
            let object = crate::call::call(&ctx, &Value::Class(&HELPERS[0]), Args::new()).unwrap();
            if let (Value::Instance(i), Some(env)) = (&object, env) {
                i.attrs.borrow_mut().insert("env".into(), env);
            }
            object
        };
        assert_eq!(term(None, [none(), none(), helper(None)]), "All");
        let known = helper(Some(Value::Env(env("nl"))));
        assert_eq!(term(None, [none(), none(), known]), "Alles");
        // One that says that it has none is asked no further, unlike one that fails.
        let without = [1, 2].map(|at| {
            let object = crate::call::call(&ctx, &Value::Class(&HELPERS[at]), Args::new()).unwrap();
            let args = Args::new().pos(Value::str("All"));
            told(&ctx, "m", args, [none(), none(), object]).map(|text| str(&text))
        });
        assert_eq!(without[0].as_deref().ok(), Some("All"));
        assert_eq!(without[1].as_ref().map_err(|e| &*e.kind), Err("ValueError"));
        let mut kwargs = Dict::default();
        kwargs.insert(Value::str("context"), context("nl")).unwrap();
        assert_eq!(
            term(None, [none(), Value::dict(kwargs), own("en_US")]),
            "Alles"
        );
    }

    /// A text that is translated when it is read, as Odoo's `LazyGettext` asks
    /// for it.
    #[test]
    fn a_text_of_a_module_in_a_language() {
        struct French;
        impl Host for French {
            fn field_type(&self, _: &str, _: &str) -> Option<FieldType> {
                None
            }
            fn field(&self, _: &Ctx, _: &Records, name: &str) -> R {
                Err(Exc::not_lowered(name))
            }
            fn language(&self) -> R<Option<Rc<str>>> {
                Ok(Some("fr_FR".into()))
            }
            fn translation(&self, module: &str, _: &str, term: &str) -> R<Option<Rc<str>>> {
                Ok((term == "%(n)s of %(m)s").then(|| format!("%(n)s de %(m)s [{module}]").into()))
            }
        }
        let ctx = Ctx::new(Rc::new(French), &[], 12);
        let call = |name, args| crate::builtins::call(&ctx, name, args).unwrap();
        let of = |name| {
            str(&call(
                "odoo.translate.module",
                Args::new().pos(Value::str(name)),
            ))
        };
        assert_eq!(of("odoo.addons.account.models.move"), "account");
        assert_eq!(of("odoo.tools.misc"), "base");
        assert_eq!(of(""), "base");
        assert_eq!(of("sale"), "sale");
        let source = |args| repr(&call("odoo.translate.source", args));
        let level = || Args::new().pos(Value::Int(2));
        assert_eq!(source(level()), "('base', 'fr_FR')");
        let named = level().pos(Value::str("odoo.addons.sale.x"));
        assert_eq!(source(named), "('sale', 'fr_FR')");
        let english = level().pos(Value::str("m")).pos(Value::str("en_US"));
        assert_eq!(source(english), "('m', 'en_US')");
        let mut given = Dict::default();
        given.insert(Value::str("n"), Value::Int(1)).unwrap();
        given.insert(Value::str("m"), Value::Int(2)).unwrap();
        let text = |addon, language| {
            let args = Args::new().pos(Value::str(addon)).pos(Value::str(language));
            let args = args.pos(Value::str("%(n)s of %(m)s"));
            str(&call(
                "odoo.translate.text",
                args.pos(Value::dict(given.clone())),
            ))
        };
        assert_eq!(text("sale", "fr_FR"), "1 de 2 [odoo.addons.sale]");
        assert_eq!(text("base", "fr_FR"), "1 de 2 [base]");
        assert_eq!(text("sale", "en_US"), "1 of 2");
        let plain = Args::new().pos(Value::str("base")).pos(Value::str("en_US"));
        let plain = plain.pos(Value::str("100%")).pos(Value::tuple(Vec::new()));
        assert_eq!(str(&call("odoo.translate.text", plain)), "100%");
    }
}
