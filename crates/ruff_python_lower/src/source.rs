//! The slice as parsed: modules, their imports and functions, and the methods
//! of each model in override order.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail};
use ruff_python_ast::{Expr, ModModule, Stmt, StmtFunctionDef};
use ruff_python_parser::parse_module;
use ruff_source_file::LineIndex;
use ruff_text_size::{Ranged, TextSize};

use crate::config::Config;

pub struct Module {
    pub name: String,
    pub path: String,
    pub text: String,
    lines: LineIndex,
    ast: ModModule,
    /// Local name to qualified name.
    pub imports: BTreeMap<String, String>,
}

impl Module {
    pub fn new(name: &str, path: &str, text: String) -> Result<Self> {
        let parsed = parse_module(&text).with_context(|| format!("{path} does not parse"))?;
        let mut module = Self {
            name: name.to_owned(),
            path: path.to_owned(),
            lines: LineIndex::from_source_text(&text),
            text,
            ast: parsed.into_syntax(),
            imports: BTreeMap::new(),
        };
        let mut imports = BTreeMap::new();
        for stmt in &module.ast.body {
            match stmt {
                Stmt::Import(import) => {
                    for alias in &import.names {
                        // `import a.b` binds `a`; `import a.b as c` binds `a.b`.
                        let (local, qualified) = match &alias.asname {
                            Some(asname) => (asname.as_str(), alias.name.as_str()),
                            None => {
                                let root = alias.name.split('.').next().unwrap_or_default();
                                (root, root)
                            }
                        };
                        imports.insert(local.to_owned(), qualified.to_owned());
                    }
                }
                Stmt::ImportFrom(from) => {
                    let base = module.import_base(
                        from.level,
                        from.module
                            .as_ref()
                            .map(ruff_python_ast::Identifier::as_str),
                    );
                    for alias in &from.names {
                        let local = alias.asname.as_ref().unwrap_or(&alias.name);
                        imports.insert(local.to_string(), format!("{base}.{}", alias.name));
                    }
                }
                _ => {}
            }
        }
        module.imports = imports;
        Ok(module)
    }

    fn import_base(&self, level: u32, module: Option<&str>) -> String {
        if level == 0 {
            return module.unwrap_or_default().to_owned();
        }
        let mut parts: Vec<&str> = self.name.split('.').collect();
        parts.truncate(parts.len().saturating_sub(level as usize));
        parts.extend(module);
        parts.join(".")
    }

    pub fn line(&self, at: TextSize) -> usize {
        self.lines.line_index(at).get()
    }

    pub fn loc(&self, node: &impl Ranged) -> String {
        format!("{}:{}", self.path, self.line(node.start()))
    }

    /// The function a module-level name ends up bound to: the last definition.
    pub fn function(&self, name: &str) -> Option<&StmtFunctionDef> {
        self.ast.body.iter().rev().find_map(|stmt| match stmt {
            Stmt::FunctionDef(f) if f.name.as_str() == name => Some(f),
            _ => None,
        })
    }

    /// The value of a module-level constant, when it is assigned exactly once.
    pub fn constant(&self, name: &str) -> Option<&Expr> {
        let mut found = self.ast.body.iter().filter_map(|stmt| match stmt {
            Stmt::Assign(a) => match a.targets.as_slice() {
                [Expr::Name(n)] if n.id.as_str() == name => Some(&*a.value),
                _ => None,
            },
            _ => None,
        });
        found.next().filter(|_| found.next().is_none())
    }
}

/// One definition of a method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MethodId {
    pub module: usize,
    class: usize,
    stmt: usize,
}

pub struct Slice {
    pub modules: Vec<Module>,
    /// `(model, method)` to its definitions, the overriding one last.
    pub methods: BTreeMap<(String, String), Vec<MethodId>>,
}

/// A string literal assigned to `name` in a class body.
fn class_string(body: &[Stmt], name: &str) -> Option<String> {
    body.iter().find_map(|stmt| match stmt {
        Stmt::Assign(a) => match (a.targets.as_slice(), &*a.value) {
            ([Expr::Name(n)], Expr::StringLiteral(s)) if n.id.as_str() == name => {
                Some(s.value.to_str().to_owned())
            }
            _ => None,
        },
        _ => None,
    })
}

impl Slice {
    /// Read the configured modules with `read`.
    pub fn load(config: &Config, read: &dyn Fn(&str) -> Result<String>) -> Result<Self> {
        let mut slice = Self {
            modules: Vec::new(),
            methods: BTreeMap::new(),
        };
        for spec in &config.slice.modules {
            if slice.modules.iter().any(|m| m.name == spec.name) {
                bail!("module {} is listed twice", spec.name);
            }
            let module = Module::new(&spec.name, &spec.path, read(&spec.path)?)?;
            let at = slice.modules.len();
            for (c, stmt) in module.ast.body.iter().enumerate() {
                let Stmt::ClassDef(class) = stmt else {
                    continue;
                };
                // `_name` names a model; `_inherit` alone extends one in place.
                let Some(model) = class_string(&class.body, "_name")
                    .or_else(|| class_string(&class.body, "_inherit"))
                else {
                    continue;
                };
                for (s, stmt) in class.body.iter().enumerate() {
                    if let Stmt::FunctionDef(f) = stmt {
                        slice
                            .methods
                            .entry((model.clone(), f.name.to_string()))
                            .or_default()
                            .push(MethodId {
                                module: at,
                                class: c,
                                stmt: s,
                            });
                    }
                }
            }
            slice.modules.push(module);
        }
        Ok(slice)
    }

    pub fn def(&self, id: MethodId) -> Option<&StmtFunctionDef> {
        match self.modules[id.module].ast.body.get(id.class)? {
            Stmt::ClassDef(class) => match class.body.get(id.stmt)? {
                Stmt::FunctionDef(f) => Some(f),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn module(&self, name: &str) -> Option<usize> {
        self.modules.iter().position(|m| m.name == name)
    }

    /// The models that define `method`.
    pub fn models_with<'a>(&'a self, method: &'a str) -> impl Iterator<Item = &'a str> {
        self.methods
            .keys()
            .filter(move |(_, m)| m == method)
            .map(|(model, _)| model.as_str())
    }
}
