//! The only application-specific input: which files, which roots, and what the
//! names that leave the slice mean.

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
    /// The application's exceptions: qualified name to the name of the class it
    /// derives from, one of these or a builtin.
    #[serde(default)]
    pub exceptions: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slice {
    /// Source files in load order: of two definitions of one method on one
    /// model, the later overrides.
    pub modules: Vec<Module>,
    /// `model.method` or `module.function`. What they reach is compiled too.
    pub roots: Vec<String>,
    /// Patterns of files outside the slice that may redefine a compiled method,
    /// as `addons/*/models/*.py`. The first `*` is the part of the application
    /// that a file belongs to.
    #[serde(default)]
    pub others: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    /// The dotted name other modules import it by.
    pub name: String,
    /// Its path in the checkout.
    pub path: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    /// Method names the host answers, also where the slice defines them.
    #[serde(default)]
    pub calls: Vec<String>,
    /// Those of `calls` that the slice does define, each with the reason why
    /// the host answers instead. One that is missing here is an error: what is
    /// written by hand although it could be compiled must not go unnoticed.
    #[serde(default)]
    pub instead: BTreeMap<String, String>,
    /// Source files that are searched for what the slice does not define, by
    /// the layer they belong to (the ORM, SQL, storage). A name found in none
    /// means that a layer is missing here.
    #[serde(default)]
    pub intake: BTreeMap<String, Vec<String>>,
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
