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
    /// The decorator that is its second argument, which is one that is [`Kept`](Self::Kept).
    /// The first one says whether, and the application says here that it does.
    Conditional,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slice {
    /// Source files in load order: of two definitions of one method on one
    /// model, the later overrides.
    pub modules: Vec<Module>,
    /// `model.method` or `module.function`. What they reach is compiled too.
    pub roots: Vec<String>,
    /// More roots, written like `roots`, that are compiled so that each has a
    /// body under its name and that nothing calls where the program runs. What
    /// only they reach is compiled like the rest, and `others` leaves out who
    /// redefines it: a definition that never runs is replaced by nobody.
    #[serde(default)]
    pub named: Vec<String>,
    /// Methods (`model.method`) where the way from the roots ends, as if a
    /// named root had them. They are compiled, and a call of a root's run that
    /// comes to one runs it: it is for the program to refuse what lies behind
    /// them there, since who redefines it is not among those of the roots but in
    /// a table of its own.
    #[serde(default)]
    pub apart: Vec<String>,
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
    /// What the names of the modules begin with that are of a part of the
    /// application which may not be installed, as `odoo.addons.`: the part is
    /// what follows, up to the next dot. A method that such a module adds on
    /// top of another part's runs only where the host has the part.
    #[serde(default)]
    pub parts: Option<String>,
}

impl Slice {
    /// The part of the application that a module is of, if it is of one.
    pub(crate) fn part<'a>(&self, module: &'a str) -> Option<&'a str> {
        let rest = module.strip_prefix(self.parts.as_deref()?)?;
        rest.split('.').next().filter(|part| !part.is_empty())
    }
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
    /// has one. `builtins` is Python's own module for the unqualified names.
    pub(crate) fn alias(&self, name: &str) -> Option<String> {
        let mut head = name;
        loop {
            if let Some(to) = self.aliases.get(head) {
                return Some(format!("{to}{}", &name[head.len()..]));
            }
            match head.rsplit_once('.') {
                Some((shorter, _)) => head = shorter,
                None => return name.strip_prefix("builtins.").map(ToOwned::to_owned),
            }
        }
    }

    /// A name and what its aliases lead to, to the end of the chain (a
    /// re-export of a re-export). A circle ends at the first name that comes
    /// again, and one that makes the name longer each time round ends at a
    /// name that is longer than the first one and all aliases together, with
    /// what they stand for: no alias is so long that it would still apply.
    pub(crate) fn names(&self, name: &str) -> impl Iterator<Item = String> {
        let aliases = self.aliases.iter();
        let longest = name.len()
            + aliases
                .map(|(from, to)| from.len() + to.len())
                .sum::<usize>();
        let mut seen = vec![name.to_owned()];
        std::iter::successors(Some(name.to_owned()), move |name| {
            let next = self.alias(name)?;
            if next.len() > longest || seen.contains(&next) {
                return None;
            }
            seen.push(next.clone());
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
        assert_eq!(names, ["a", "b"]);
    }

    /// A circle that makes the name longer each time round ends too.
    #[test]
    fn aliases_that_grow_end() {
        let grows = config("\"x\" = \"x.y\"\n");
        assert_eq!(grows.names("x").last().as_deref(), Some("x.y.y"));
        let indirect = config("\"a\" = \"b\"\n\"b\" = \"a.x\"\n");
        assert!(indirect.names("a").count() < 20);
    }

    /// An alias may come again in a chain that ends.
    #[test]
    fn an_alias_comes_again_for_another_name() {
        let shorter = config("\"a\" = \"b\"\n\"b.x\" = \"a\"\n");
        let names: Vec<String> = shorter.names("a.x").collect();
        assert_eq!(names, ["a.x", "b.x", "a", "b"]);
        let other = config("\"a\" = \"b\"\n\"b.x\" = \"a.y\"\n\"b.y\" = \"None\"\n");
        let names: Vec<String> = other.names("a.x").collect();
        assert_eq!(names, ["a.x", "b.x", "a.y", "b.y", "None"]);
        // A name may grow until it is one that has an alias.
        let grows = config("\"a\" = \"a.x\"\n\"a.x.x.x.x\" = \"None\"\n");
        assert_eq!(grows.names("a").last().as_deref(), Some("None"));
        // What Python's own module has is named once.
        let names: Vec<String> = config("").names("builtins.len").collect();
        assert_eq!(names, ["builtins.len", "len"]);
    }
}
