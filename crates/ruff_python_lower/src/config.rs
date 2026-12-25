//! The only application-specific input: which files, which roots, and what the
//! names that leave the slice mean.

use ruff_python_polyfill::call::GETTER;
use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The namespace of the Codegraph symbols.
    pub namespace: String,
    /// The environment variable that holds the source checkout.
    pub source_env: String,
    /// The commit the checkout must be at.
    pub source_revision: String,
    /// Directory for the generated Rust, relative to the config file.
    pub output: String,
    /// Directory for the Codegraph store and the report, relative to the
    /// config file.
    pub harvest: String,
    pub slice: Slice,
    /// Qualified names and what they mean: a polyfill primitive, or another
    /// qualified name (a re-export).
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub boundary: Boundary,
    #[serde(default)]
    pub generators: Generators,
    /// The application's decorators of methods, by qualified name: which of
    /// Python's own each works as.
    #[serde(default)]
    pub decorators: BTreeMap<String, Decorator>,
    /// The application's exceptions: qualified name to the name of the class it
    /// derives from, one of these or a builtin.
    #[serde(default)]
    pub exceptions: BTreeMap<String, String>,
}

/// What a decorator makes of a function in a class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decorator {
    Property,
    CachedProperty,
    /// A property of the class.
    ClassProperty,
    /// Nothing that shows in a call.
    Transparent,
    /// Of a method of a model: what it gives is kept, by the model and by what
    /// the decorator is given as text, each an expression over the arguments,
    /// until the host forgets it.
    Kept,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slice {
    /// Source files in load order: of two definitions of one method on one
    /// model, the later overrides.
    pub modules: Vec<Module>,
    /// `model.method` or `module.function`. What they reach is compiled too.
    pub roots: Vec<String>,
    /// The classes that are no models: each by its qualified name, or all of a
    /// module by the name of that.
    #[serde(default)]
    pub classes: Vec<String>,
    /// Patterns of files outside the slice that may redefine a compiled method,
    /// as `addons/*/models/*.py`. The first `*` is the part of the application
    /// that a file belongs to.
    #[serde(default)]
    pub others: Vec<String>,
    /// The class of a module here that every model has below what it names.
    #[serde(default)]
    pub base: Option<Base>,
}

/// The class that every model derives from. Its methods are compiled as those of
/// a model, but for the ones that the boundary or the runtime answers.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Base {
    /// Its qualified name.
    pub class: String,
    /// The model that stands for it, which others may extend.
    pub model: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    /// The dotted name other modules import it by.
    pub name: String,
    /// Its path in the checkout.
    pub path: String,
    /// Whether the path is relative to the config file instead: a module of
    /// Python's own library, say.
    #[serde(default)]
    pub beside: bool,
}

impl Module {
    /// Its path as it is read: with [`BESIDE`] where it is not one of the
    /// checkout.
    pub(crate) fn place(&self) -> String {
        let beside = if self.beside { BESIDE } else { "" };
        format!("{beside}{}", self.path)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    /// Methods the host answers, also where the slice defines them: a name for
    /// every model, or `model.method` for one.
    #[serde(default)]
    pub calls: Vec<String>,
    /// Method names that the host has a definition of too, below those of the
    /// slice: for models without one of their own, and for the `super()` of the
    /// last one that has.
    #[serde(default)]
    pub base: Vec<String>,
    /// Functions of modules that the host answers, by qualified name. One that
    /// the slice defines needs its reason in `instead` too.
    #[serde(default)]
    pub functions: Vec<String>,
    /// Those of `calls` that the slice does define, each with the reason why
    /// the host answers instead. One that is missing here is an error: what is
    /// written by hand although it could be compiled must not go unnoticed.
    #[serde(default)]
    pub instead: BTreeMap<String, String>,
    /// By class that is no model, the members that the host answers for its
    /// objects and for those of what derives from it, each with the reason. The
    /// host is asked for the objects that it has, which are the fields: one that
    /// the program makes itself has no such member, and says so.
    #[serde(default)]
    pub members: BTreeMap<String, BTreeMap<String, String>>,
    /// Source files that are searched for what the slice does not define, by
    /// the layer they belong to (the ORM, SQL, storage). A name found in none
    /// means that a layer is missing here.
    #[serde(default)]
    pub intake: BTreeMap<String, Vec<String>>,
}

/// Begins the path of a module that lies beside the config file: no path has
/// this character.
pub const BESIDE: &str = "\0";

impl Config {
    /// One step along the aliases: of the name, or of the longest prefix that
    /// has one, with the alias that was followed. `builtins` is Python's own
    /// module for the unqualified names, and no alias.
    fn step<'a>(&'a self, name: &str) -> Option<(Option<&'a str>, String)> {
        let mut head = name;
        loop {
            if let Some((from, to)) = self.aliases.get_key_value(head) {
                return Some((Some(from), format!("{to}{}", &name[head.len()..])));
            }
            match head.rsplit_once('.') {
                Some((shorter, _)) => head = shorter,
                None => {
                    let own = name.strip_prefix("builtins.")?;
                    return Some((None, own.to_owned()));
                }
            }
        }
    }

    /// A name and what its aliases lead to, to the end of the chain (a
    /// re-export of a re-export). An alias is followed again only for a name
    /// that it leaves less of than before, so a circle ends where it would
    /// begin again, also one that makes the name longer.
    pub(crate) fn names(&self, name: &str) -> impl Iterator<Item = String> {
        // By alias, how much of a name it left over at the least.
        let mut followed: Vec<(&str, usize)> = Vec::new();
        std::iter::successors(Some(name.to_owned()), move |name| {
            let (alias, next) = self.step(name)?;
            if let Some(alias) = alias {
                let rest = name.len() - alias.len();
                match followed.iter_mut().find(|(known, _)| *known == alias) {
                    Some((_, least)) if rest >= *least => return None,
                    Some((_, least)) => *least = rest,
                    None => followed.push((alias, rest)),
                }
            }
            Some(next)
        })
    }
}

impl Boundary {
    /// Whether the host answers `method` of `model` instead of the slice.
    pub fn cuts(&self, model: &str, method: &str) -> bool {
        let method = method.trim_end_matches(GETTER);
        self.calls.iter().any(|call| call == method) || self.cuts_only(model, method)
    }

    /// Whether it does so for this model by name.
    pub fn cuts_only(&self, model: &str, method: &str) -> bool {
        self.calls.iter().any(|call| is_method(call, model, method))
    }

    /// The declared call that cuts off this method: `model.method` where the
    /// model is named, or else `method`.
    pub fn crossed(&self, model: &str, method: &str) -> Option<String> {
        // A property is cut off by its name like a method.
        let method = method.trim_end_matches(GETTER);
        if self.cuts_only(model, method) {
            return Some(format!("{model}.{method}"));
        }
        self.cuts(model, method).then(|| method.to_owned())
    }

    /// How the ledger names a function of the host: by its last part, as the
    /// intake is searched, unless it is cut off of the slice.
    pub fn asked<'a>(&self, function: &'a str) -> &'a str {
        if self.instead.contains_key(function) {
            return function;
        }
        function.rsplit('.').next().unwrap_or(function)
    }

    /// Whether the host answers `member` of a class that is no model.
    pub fn answers_member(&self, member: &str) -> bool {
        self.members.values().any(|own| own.contains_key(member))
    }

    /// Whether the host answers `method` of any model.
    pub fn answers(&self, method: &str) -> bool {
        self.calls.iter().chain(&self.base).any(|m| m == method)
    }
}

/// Whether `call` is `model.method`.
pub(crate) fn is_method(call: &str, model: &str, method: &str) -> bool {
    call.rsplit_once('.') == Some((model, method))
}

/// A generator function runs up front here, not interleaved with its consumer.
/// That is only the same when the consumer changes nothing the generator reads,
/// which no compiler can see, so each one is listed with the reason.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Generators {
    #[serde(default)]
    pub eager: BTreeMap<String, String>,
}

#[cfg(test)]
mod tests {
    use super::Config;

    fn config(aliases: &str) -> Config {
        let text = format!(
            "namespace = \"n\"\nsource_env = \"E\"\nsource_revision = \"r\"\noutput = \".\"\nharvest = \".\"\n\
             [slice]\nmodules = []\nroots = []\n[aliases]\n{aliases}"
        );
        toml::from_str(&text).unwrap()
    }

    #[test]
    fn aliases_are_followed_to_their_end() {
        let rows: Vec<String> = (0..12)
            .map(|n| format!("\"a{n}\" = \"a{}\"", n + 1))
            .collect();
        let chain = rows.join("\n");
        let names: Vec<String> = config(&chain).names("a0.x").collect();
        assert_eq!(names.len(), 13);
        assert_eq!(names.last().map(String::as_str), Some("a12.x"));
    }

    #[test]
    fn aliases_in_a_circle_end_where_they_began() {
        let names: Vec<String> = config("\"a\" = \"b\"\n\"b\" = \"a\"\n")
            .names("a")
            .collect();
        assert_eq!(names, ["a", "b", "a"]);
    }

    /// A circle that makes the name longer each time round ends too.
    #[test]
    fn aliases_that_grow_end() {
        let names: Vec<String> = config("\"x\" = \"x.y\"\n").names("x").collect();
        assert_eq!(names, ["x", "x.y"]);
        let indirect = config("\"a\" = \"b\"\n\"b\" = \"a.x\"\n");
        let names: Vec<String> = indirect.names("a").collect();
        assert_eq!(names, ["a", "b", "a.x"]);
        // An alias that comes again for less of the name goes on.
        let shorter = config("\"a\" = \"b\"\n\"b.x\" = \"a\"\n");
        let names: Vec<String> = shorter.names("a.x").collect();
        assert_eq!(names, ["a.x", "b.x", "a", "b"]);
        // What Python's own module has is named once.
        let names: Vec<String> = config("").names("builtins.len").collect();
        assert_eq!(names, ["builtins.len", "len"]);
    }
}
