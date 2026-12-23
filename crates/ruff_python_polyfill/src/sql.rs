//! Odoo's `SQL`: code with its parameters, which can be put into other `SQL`.

use std::rc::Rc;

use crate::call::Params;
use crate::value::{Exc, R, Value};

/// SQL code in which each `%s` stands for the parameter at its place, and
/// `%%` for a percent sign.
#[derive(Debug, Clone, Default)]
pub struct Sql {
    pub code: String,
    pub params: Vec<Value>,
}

impl Sql {
    /// `SQL(code, *args)`: an argument that is `SQL` itself goes into the code,
    /// any other becomes a parameter.
    fn new(code: &str, args: Vec<Value>) -> R<Self> {
        let mut args = args.into_iter();
        let mut out = Self::default();
        out.fill(code, |sql, name| {
            if name.is_some() {
                return Err(Exc::type_error("format requires a mapping"));
            }
            let arg = args
                .next()
                .ok_or_else(|| Exc::type_error("not enough arguments for format string"))?;
            sql.put(arg);
            Ok(())
        })?;
        if args.next().is_some() {
            return Err(Exc::type_error(
                "not all arguments converted during string formatting",
            ));
        }
        Ok(out)
    }

    /// `SQL(code, **kwargs)`.
    fn named(code: &str, kwargs: &Value) -> R<Self> {
        let mut out = Self::default();
        out.fill(code, |sql, name| {
            let name =
                name.ok_or_else(|| Exc::not_lowered("SQL() with '%s' and named arguments"))?;
            let arg = kwargs.with_dict(|d| d.get(&Value::str(name)).cloned());
            sql.put(arg.ok_or_else(|| Exc::new("KeyError", format!("'{name}'")))?);
            Ok(())
        })?;
        Ok(out)
    }

    /// Copy `code`, and call `place` where it has `%s` or `%(name)s`.
    fn fill(
        &mut self,
        code: &str,
        mut place: impl FnMut(&mut Self, Option<&str>) -> R<()>,
    ) -> R<()> {
        let mut rest = code;
        while let Some((before, after)) = rest.split_once('%') {
            self.code.push_str(before);
            if let Some(after) = after.strip_prefix('%') {
                self.code.push_str("%%");
                rest = after;
            } else if let Some(after) = after.strip_prefix('s') {
                place(self, None)?;
                rest = after;
            } else if let Some((name, after)) =
                after.strip_prefix('(').and_then(|a| a.split_once(")s"))
            {
                place(self, Some(name))?;
                rest = after;
            } else {
                return Err(Exc::not_lowered(format!("the format of SQL({code:?})")));
            }
        }
        self.code.push_str(rest);
        Ok(())
    }

    fn put(&mut self, arg: Value) {
        if let Value::Sql(sql) = arg {
            self.code.push_str(&sql.code);
            self.params.extend(sql.params.iter().cloned());
        } else {
            self.code.push_str("%s");
            self.params.push(arg);
        }
    }

    /// `self.join(args)`: `self` between the arguments.
    #[must_use]
    pub fn join(&self, args: Vec<Value>) -> Self {
        let mut out = Self::default();
        for (i, arg) in args.into_iter().enumerate() {
            if i > 0 {
                out.code.push_str(&self.code);
                out.params.extend(self.params.iter().cloned());
            }
            out.put(arg);
        }
        out
    }

    fn identifier(names: &[Value]) -> R<Self> {
        let mut quoted = Vec::new();
        for name in names {
            match name {
                // What `IDENT_RE` and `str.isidentifier` have in common.
                Value::Str(name)
                    if name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
                {
                    quoted.push(format!("\"{name}\""));
                }
                other => {
                    let name = crate::format::repr(other);
                    return Err(Exc::not_lowered(format!("SQL.identifier({name})")));
                }
            }
        }
        Ok(Self {
            code: quoted.join("."),
            params: Vec::new(),
        })
    }

    /// An attribute that is not a method.
    pub(crate) fn attr(&self, name: &str) -> R {
        match name {
            "code" => Ok(Value::str(self.code.as_str())),
            "params" => Ok(Value::list(self.params.clone())),
            "to_flush" => Err(Exc::not_lowered("SQL.to_flush")),
            _ => Err(Exc::new(
                "AttributeError",
                format!("'SQL' object has no attribute '{name}'"),
            )),
        }
    }

    pub fn repr(&self) -> String {
        let code = Value::str(self.code.as_str());
        let parts = std::iter::once(&code).chain(&self.params);
        let parts: Vec<String> = parts.map(crate::format::repr).collect();
        format!("SQL({})", parts.join(", "))
    }
}

/// `SQL(...)` and `SQL.identifier(...)`; `None` for any other name.
pub(crate) fn call(name: &str, p: &mut Params) -> R<Option<Value>> {
    if !matches!(name, "odoo.SQL" | "odoo.SQL.identifier") {
        return Ok(None);
    }
    // Which fields the caller must write out before it runs the query. The
    // host decides that by itself.
    let refuse = |fields: Option<Value>| match fields {
        Some(fields) if !fields.is_none() => Err(Exc::not_lowered(format!("{name}(to_flush=...)"))),
        _ => Ok(()),
    };
    let sql = if name == "odoo.SQL.identifier" {
        let mut names = vec![p.required("name")?];
        names.extend(p.optional("subname")?.filter(|v| !v.is_none()));
        refuse(p.optional("to_flush")?)?;
        Sql::identifier(&names)?
    } else {
        refuse(p.keyword_only("to_flush"))?;
        let code = p.positional_only().unwrap_or_else(|| Value::str(""));
        let args = crate::iter(&p.varargs())?.collect()?;
        let kwargs = p.kwargs()?;
        match (&code, args.is_empty(), kwargs.truthy()) {
            (_, false, true) => {
                return Err(Exc::type_error(
                    "SQL() takes either positional arguments, or named arguments",
                ));
            }
            (Value::Sql(sql), true, false) => (**sql).clone(),
            (Value::Sql(_), ..) => {
                return Err(Exc::type_error(
                    "SQL() unexpected arguments when code has type SQL",
                ));
            }
            (Value::Str(code), _, false) => Sql::new(code, args)?,
            (Value::Str(code), _, true) => Sql::named(code, &kwargs)?,
            _ => return Err(Exc::type_error("SQL() takes a string")),
        }
    };
    Ok(Some(Value::Sql(Rc::new(sql))))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::call;
    use crate::MemoryHost;
    use crate::call::{Args, Ctx, Params};
    use crate::value::{R, Value};

    fn sql(args: Args) -> R {
        let mut p = Params::new("SQL", args);
        call("odoo.SQL", &mut p).map(Option::unwrap)
    }

    fn repr(value: &Value) -> String {
        crate::format::repr(value)
    }

    /// The expected text is what `repr` gives for the same calls of
    /// `odoo.tools.SQL` in Odoo 19.
    #[test]
    fn code_and_parameters_combine() {
        let name = |parts: &[&str]| {
            let args = parts.iter().fold(Args::new(), |a, p| a.pos(Value::str(*p)));
            call("odoo.SQL.identifier", &mut Params::new("identifier", args))
                .unwrap()
                .unwrap()
        };
        let part = sql(Args::new()
            .pos(Value::str("%s = %s AND x LIKE 'a%%'"))
            .pos(name(&["t", "id"]))
            .pos(Value::Int(3)))
        .unwrap();
        assert_eq!(repr(&part), r#"SQL('"t"."id" = %s AND x LIKE \'a%%\'', 3)"#);
        let named = sql(Args::new()
            .pos(Value::str("%(a)s, %(b)s, %(a)s"))
            .kw("a", Value::Int(1))
            .kw("b", part.clone()))
        .unwrap();
        assert_eq!(
            repr(&named),
            r#"SQL('%s, "t"."id" = %s AND x LIKE \'a%%\', %s', 1, 3, 1)"#
        );
        let Value::Sql(or) = sql(Args::new().pos(Value::str(" OR "))).unwrap() else {
            panic!("no SQL");
        };
        let joined = or.join(vec![part, Value::Int(7)]);
        assert_eq!(
            joined.repr(),
            r#"SQL('"t"."id" = %s AND x LIKE \'a%%\' OR %s', 3, 7)"#
        );
        assert_eq!(or.join(Vec::new()).repr(), "SQL('')");
        assert_eq!(repr(&name(&["account_move"])), r#"SQL('"account_move"')"#);
        let mut p = Params::new(
            "identifier",
            Args::new()
                .pos(Value::str("t"))
                .pos(Value::None)
                .pos(Value::None),
        );
        let quoted = call("odoo.SQL.identifier", &mut p).unwrap().unwrap();
        p.finish().unwrap();
        assert_eq!(repr(&quoted), r#"SQL('"t"')"#);
    }

    #[test]
    fn it_is_known_by_its_class_and_attributes() {
        let ctx = Ctx::new(Rc::new(MemoryHost::default()), &[], 12);
        let query = sql(Args::new().pos(Value::str("%s")).pos(Value::Int(1))).unwrap();
        let run = |name, second: Value| {
            crate::builtins::call(&ctx, name, Args::new().pos(query.clone()).pos(second))
        };
        let yes = |value: R| value.unwrap().truthy();
        assert!(yes(run("isinstance", Value::Builtin("odoo.SQL"))));
        assert!(!yes(run("isinstance", Value::Builtin("str"))));
        assert!(yes(run("hasattr", Value::str("params"))));
        assert!(!yes(run("hasattr", Value::str("parameters"))));
        assert_eq!(repr(&run("getattr", Value::str("code")).unwrap()), "'%s'");
        // What is there but not kept must not look absent.
        for (name, attribute) in [("hasattr", "to_flush"), ("getattr", "join")] {
            let error = run(name, Value::str(attribute)).unwrap_err();
            assert_eq!(&*error.kind, "NotLoweredError");
        }
        // Equal is not the same, and the same is equal even with a NaN in it.
        let nan = || {
            let args = Args::new().pos(Value::str("%s"));
            sql(args.pos(Value::Float(f64::NAN))).unwrap()
        };
        let (one, copy) = (nan(), sql(Args::new().pos(query.clone())).unwrap());
        assert!(one.py_eq(&one.clone()) && !one.py_eq(&nan()));
        assert!(crate::ops::is(&one, &one.clone()));
        assert!(query.py_eq(&copy) && !crate::ops::is(&query, &copy));
        let only = Args::new().pos(Value::list(vec![query.clone()]));
        let joined = crate::methods::call(&ctx, &one, "join", only).unwrap();
        assert!(crate::ops::is(&query, &joined));
        let error = crate::ops::attr(&ctx, &query, "to_flush").unwrap_err();
        assert_eq!(&*error.kind, "NotLoweredError");
    }

    #[test]
    fn a_format_and_its_arguments_must_fit() {
        let text = |code: &str| Args::new().pos(Value::str(code));
        for (args, kind) in [
            (text("%s"), "TypeError"),
            (text("x").pos(Value::Int(1)), "TypeError"),
            (text("%(a)s").kw("b", Value::Int(1)), "KeyError"),
            (
                text("%s").pos(Value::Int(1)).kw("a", Value::Int(1)),
                "TypeError",
            ),
            (text("%d").pos(Value::Int(1)), "NotLoweredError"),
            (text("x").kw("to_flush", Value::Int(1)), "NotLoweredError"),
        ] {
            assert_eq!(&*sql(args).unwrap_err().kind, kind);
        }
        let quoted = Args::new().pos(Value::str("a\"b"));
        assert!(
            call(
                "odoo.SQL.identifier",
                &mut Params::new("identifier", quoted)
            )
            .is_err()
        );
    }
}
