//! The C++ intake arm of Codegraph: what libclang witnessed about a set of
//! translation units, written as the store `lance-graph-codegraph` reads.
//!
//! This is the C++ counterpart of `ruff_charon` (the Rust arm). It produces
//! the same three forms, in the same formats, so one reader serves both:
//!
//! - [`relations`]: relation rows (`DEFINES`, `PUBLIC`, `CALLS_RESOLVED`,
//!   `MAY_DISPATCH`, `UNRESOLVED_CALL`), each with a source span, plus
//!   [`Residual`]s and a [`Receipt`] whose conservation check is
//!   `harvested == represented + residual`;
//! - [`write_store`]: `<crate>.rows.tsv` (version 2), `<crate>.residuals.tsv`
//!   and `<crate>.files.tsv`, the artifact set `lance-graph-codegraph` opens;
//! - [`kythe_entries`]: Kythe entries (`defines`, `ref/call`, `childof`) in the
//!   JSON shape `ruff_charon::kythe_entries` writes, with language `c++`.
//!
//! The witness is libclang. A row records only what libclang resolved:
//!
//! | call site | libclang reports | row |
//! |---|---|---|
//! | named callee (function, method, constructor, operator) | the declaration | `CALLS_RESOLVED` to its qualified name |
//! | virtual method | the declaration, flagged virtual | `MAY_DISPATCH` to the declared method |
//! | function pointer, member pointer | no callable declaration | `UNRESOLVED_CALL dynamic` |
//! | a name that depends on a template parameter | no declaration yet | residual `CALLEE_NOT_NAMED` |
//!
//! A call into a template specialisation is recorded against the template it
//! specialises, so `search<Root>` and `search<PV>` are one callee, the one
//! defined by the `template<NodeType>` definition.
//!
//! Definitions are taken only from each translation unit's own file, so a
//! header included by several units is not harvested several times. Function
//! templates are definitions here (the `events` arm does not yet harvest
//! them). Implicit calls the compiler inserts without a call expression
//! (destructors at scope end, implicit conversions) are not rows.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

use clang::{Accessibility, Clang, Entity, EntityKind, Index, Linkage, Unsaved};

use crate::clang_walker::{calls_a_returned_function, qualified_name};
use crate::events::method_iri;

/// The grade every row carries: libclang resolved the fact while compiling.
pub const GRADE: &str = "COMPILER";

/// The version of `<crate>.rows.tsv`, the one `lance-graph-codegraph` reads.
pub const ROWS_VERSION: u32 = 2;

/// A byte span in a source file, as `lance-graph-codegraph` reads it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Site {
    pub file: String,
    pub start: u32,
    pub end: u32,
}

/// One relation row.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Relation {
    pub predicate: &'static str,
    pub subject: String,
    pub object: String,
    pub site: Option<Site>,
}

/// A fact that was read but could not be written as a row.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Residual {
    pub reason: &'static str,
    pub subject: String,
}

/// Counts of what was read and what became of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Receipt {
    /// Definitions plus call expressions read from their bodies.
    pub harvested: usize,
    pub represented: usize,
    pub residual: usize,
}

impl Receipt {
    /// Every harvested fact is either a row or a residual, never neither.
    pub fn conserved(&self) -> bool {
        self.harvested == self.represented + self.residual
    }

    fn add(&mut self, other: Receipt) {
        self.harvested += other.harvested;
        self.represented += other.represented;
        self.residual += other.residual;
    }
}

/// What one translation unit yielded.
#[derive(Debug, Clone, Default)]
pub struct TuRelations {
    pub rows: Vec<Relation>,
    pub residuals: Vec<Residual>,
    pub receipt: Receipt,
    /// The unit's own file, as written in the rows.
    pub file: String,
    /// FNV-1a 64 of the file's bytes, as `ruff_charon::store::fnv64` computes it.
    pub fnv64: u64,
    /// Error diagnostics. A unit with any is PARTIAL: its absent rows are not
    /// evidence of absence.
    pub diagnostics: Vec<String>,
    /// The bytes that were parsed and hashed. Byte spans in `rows` index this
    /// snapshot, so [`kythe_entries`] emits it rather than re-reading the file.
    pub source: Vec<u8>,
}

/// FNV-1a 64, identical to `ruff_charon::store::fnv64`.
pub fn fnv64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn defines_body(k: EntityKind) -> bool {
    matches!(
        k,
        EntityKind::Method
            | EntityKind::Constructor
            | EntityKind::Destructor
            | EntityKind::ConversionFunction
            | EntityKind::FunctionDecl
            | EntityKind::FunctionTemplate
    )
}

/// The definition a call names, normalised to the template it specialises.
/// When the unit sees the definition, its spelling is used, so a forward
/// declaration that names its parameters differently still joins.
fn callee_definition(r: Entity<'_>) -> Entity<'_> {
    let t = r.get_template().unwrap_or(r);
    t.get_definition().unwrap_or(t)
}

/// The path of the file an entity is located in, with `strip` removed.
fn entity_file(e: &Entity<'_>, strip: &str) -> Option<String> {
    let f = e.get_location()?.get_file_location().file?;
    let shown = f.get_path().display().to_string();
    Some(shown.strip_prefix(strip).unwrap_or(&shown).to_owned())
}

/// The template parameter list of a function template, as kinds and types:
/// `typename` for a type parameter, the parameter's type for a non-type one,
/// `template` for a template template parameter. Names are left out, so two
/// declarations of one template agree.
fn template_params(e: &Entity<'_>) -> Option<String> {
    if e.get_kind() != EntityKind::FunctionTemplate {
        return None;
    }
    let ps: Vec<String> = e
        .get_children()
        .into_iter()
        .filter_map(|c| match c.get_kind() {
            EntityKind::TemplateTypeParameter => Some("typename".to_owned()),
            EntityKind::NonTypeTemplateParameter => c.get_type().map(|t| t.get_display_name()),
            EntityKind::TemplateTemplateParameter => Some("template".to_owned()),
            _ => None,
        })
        .collect();
    Some(ps.join(","))
}

/// The names of a function template's parameters, in declaration order.
fn template_param_names(e: &Entity<'_>) -> Vec<String> {
    e.get_children()
        .into_iter()
        .filter(|c| {
            matches!(
                c.get_kind(),
                EntityKind::TemplateTypeParameter
                    | EntityKind::NonTypeTemplateParameter
                    | EntityKind::TemplateTemplateParameter
            )
        })
        .filter_map(|c| c.get_name())
        .collect()
}

/// `text` with every whole identifier equal to `names[i]` replaced by `$i`.
/// Two declarations of one template may name their parameters differently
/// (`f(T)` in a header, `f(U)` at the definition); the position is what they
/// share.
fn positional(text: &str, names: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        match names.iter().position(|n| n == word) {
            Some(i) => {
                out.push('$');
                out.push_str(&i.to_string());
            }
            None => out.push_str(word),
        }
        word.clear();
    };
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            word.push(ch);
        } else {
            flush(&mut word, &mut out);
            out.push(ch);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// A lambda, named by the file and byte offset of its expression (equivalently
/// of its closure class, which libclang places at the same position).
fn lambda_iri(e: &Entity<'_>, strip: &str) -> Option<String> {
    let at = e.get_location()?.get_file_location().offset;
    Some(format!("{}!lambda@{at}", entity_file(e, strip)?))
}

/// The codegraph identity of a function, built on [`method_iri`] with three
/// changes so that a definition and every call to it name the same symbol:
///
/// - a function at file scope drops the translation unit from its scope, so a
///   declaration in one file and the definition in another agree;
/// - a function with internal linkage (`static`, an anonymous namespace) is
///   prefixed with its file and `!`, so two files' helpers stay distinct;
/// - a function template carries its template parameter list, so overloads
///   that differ only there stay distinct.
pub(crate) fn cg_iri(e: &Entity<'_>, strip: &str) -> Option<String> {
    let parent = e.get_semantic_parent()?;
    // A lambda's call operator: libclang names its class after an absolute
    // path (`(lambda at /abs/f.cpp:3:9)`). It is named as its definition is,
    // by file and offset.
    if parent
        .get_name()
        .is_some_and(|n| n.starts_with("(lambda at "))
    {
        return lambda_iri(&parent, strip);
    }
    let mut iri = method_iri(e)?;
    let name = e.get_name()?;
    let head = format!("{}.{name}", qualified_name(&parent));
    if let Some(tp) = template_params(e)
        && iri.starts_with(&head)
    {
        let rest = positional(&iri[head.len()..], &template_param_names(e));
        iri = format!("{head}<{tp}>{rest}");
    }
    // The translation unit is the only cursor without a semantic parent. (This
    // `clang` crate reports its kind as `NotImplemented`, so the kind cannot
    // be tested.)
    if parent.get_semantic_parent().is_none() {
        let tu = format!("{}.", qualified_name(&parent));
        if iri.starts_with(&tu) {
            iri.drain(..tu.len());
        }
    }
    if matches!(
        e.get_linkage(),
        Some(Linkage::Internal | Linkage::UniqueExternal)
    ) && let Some(f) = entity_file(e, strip)
    {
        iri = format!("{f}!{iri}");
    }
    Some(iri)
}

fn site(e: &Entity<'_>, file: &str) -> Option<Site> {
    let range = e.get_range()?;
    let start = range.get_start().get_file_location().offset;
    let end = range.get_end().get_file_location().offset;
    Some(Site {
        file: file.to_owned(),
        start,
        end,
    })
}

fn is_public(e: &Entity<'_>) -> bool {
    match e.get_accessibility() {
        Some(a) => a == Accessibility::Public,
        None => e.get_linkage() == Some(Linkage::External),
    }
}

struct Walk<'a> {
    file: &'a str,
    strip: &'a str,
    rows: Vec<Relation>,
    residuals: Vec<Residual>,
    receipt: Receipt,
}

impl Walk<'_> {
    fn definition(&mut self, d: &Entity<'_>, iri: &str) {
        self.receipt.harvested += 1;
        self.receipt.represented += 1;
        let s = site(d, self.file);
        self.rows.push(Relation {
            predicate: "DEFINES",
            subject: iri.to_owned(),
            object: iri.to_owned(),
            site: s.clone(),
        });
        if is_public(d) {
            self.rows.push(Relation {
                predicate: "PUBLIC",
                subject: iri.to_owned(),
                object: iri.to_owned(),
                site: s,
            });
        }
        self.body(d, iri);
    }

    /// Every call expression under `e`, attributed to the definition `caller`.
    /// Nested definitions (local classes) are their own callers.
    fn body(&mut self, e: &Entity<'_>, caller: &str) {
        for c in e.get_children() {
            if defines_body(c.get_kind()) && c.is_definition() {
                if let Some(iri) = cg_iri(&c, self.strip) {
                    self.definition(&c, &iri);
                }
                continue;
            }
            // A lambda's body runs when the lambda is called, not when the
            // enclosing function runs: it is its own definition, named after
            // its position inside the function that holds it.
            if c.get_kind() == EntityKind::LambdaExpr {
                if let Some(iri) = lambda_iri(&c, self.strip) {
                    self.definition(&c, &iri);
                }
                continue;
            }
            if c.get_kind() == EntityKind::CallExpr {
                self.call(&c, caller);
            }
            self.body(&c, caller);
        }
    }

    fn call(&mut self, c: &Entity<'_>, caller: &str) {
        self.receipt.harvested += 1;
        let s = site(c, self.file);
        let Some(r) = c.get_reference() else {
            self.receipt.residual += 1;
            self.residuals.push(Residual {
                reason: "CALLEE_NOT_NAMED",
                subject: caller.to_owned(),
            });
            return;
        };
        if !defines_body(r.get_kind()) || calls_a_returned_function(c, &r) {
            // A call through a variable or a member of pointer type: the
            // callee is decided at run time.
            self.receipt.represented += 1;
            self.rows.push(Relation {
                predicate: "UNRESOLVED_CALL",
                subject: caller.to_owned(),
                object: "dynamic".to_owned(),
                site: s,
            });
            return;
        }
        let target = callee_definition(r);
        let Some(object) = cg_iri(&target, self.strip) else {
            self.receipt.residual += 1;
            self.residuals.push(Residual {
                reason: "CALLEE_NOT_NAMED",
                subject: caller.to_owned(),
            });
            return;
        };
        self.receipt.represented += 1;
        let predicate = if r.is_virtual_method() {
            "MAY_DISPATCH"
        } else {
            "CALLS_RESOLVED"
        };
        self.rows.push(Relation {
            predicate,
            subject: caller.to_owned(),
            object,
            site: s,
        });
    }
}

fn collect(e: &Entity<'_>, main: Option<clang::source::File<'_>>, w: &mut Walk<'_>) {
    let strip = w.strip;
    for c in e.get_children() {
        if defines_body(c.get_kind()) && c.is_definition() {
            let same = c
                .get_location()
                .map(|l| l.get_file_location().file)
                .is_some_and(|f| f.is_some() && f == main);
            if same && let Some(iri) = cg_iri(&c, strip) {
                w.definition(&c, &iri);
            }
            continue;
        }
        collect(&c, main, w);
    }
}

/// The relations of one translation unit. `path` is parsed with `args`; the
/// rows name the file as `path` with `strip` removed from its front.
pub fn relations(
    path: &Path,
    args: &[String],
    strip: &str,
) -> Result<TuRelations, crate::WalkError> {
    let bytes = fs::read(path).map_err(|e| crate::WalkError::Parse(e.to_string()))?;
    // libclang parses this snapshot, not the file, so the rows and the digest
    // describe the same bytes even if the file changes meanwhile. libclang
    // takes unsaved contents as text, so a file that is not UTF-8 is refused
    // rather than decoded lossily, which would shift every byte span.
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| crate::WalkError::Parse(format!("{}: not UTF-8: {e}", path.display())))?;
    let clang = Clang::new().map_err(crate::WalkError::Libclang)?;
    let index = Index::new(&clang, false, false);
    let tu = index
        .parser(path)
        .arguments(args)
        .unsaved(&[Unsaved::new(path, text)])
        .skip_function_bodies(false)
        .parse()
        .map_err(|e| crate::WalkError::Parse(e.to_string()))?;
    let diagnostics = tu
        .get_diagnostics()
        .into_iter()
        .filter(|d| d.get_severity() >= clang::diagnostic::Severity::Error)
        .map(|d| d.formatter().format())
        .collect();
    let shown = path.display().to_string();
    let file = shown.strip_prefix(strip).unwrap_or(&shown).to_owned();
    let mut w = Walk {
        file: &file,
        strip,
        rows: Vec::new(),
        residuals: Vec::new(),
        receipt: Receipt::default(),
    };
    collect(&tu.get_entity(), tu.get_file(path), &mut w);
    let (rows, residuals, receipt) = (w.rows, w.residuals, w.receipt);
    Ok(TuRelations {
        rows,
        residuals,
        receipt,
        fnv64: fnv64(&bytes),
        file,
        diagnostics,
        source: bytes,
    })
}

/// Write `<crate_name>.rows.tsv`, `.residuals.tsv` and `.files.tsv` into
/// `dir`, the artifact set `lance-graph-codegraph` opens. Refuses a unit whose
/// receipt is not conserved. Rows are written once each, in sorted order, so
/// the files are byte-identical for the same input.
pub fn write_store(dir: &Path, crate_name: &str, units: &[TuRelations]) -> io::Result<Receipt> {
    let mut receipt = Receipt::default();
    let mut rows = BTreeSet::new();
    let mut residuals = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut partial = false;
    let bad = |s: &str| s.contains(['\t', '\n', '\r']);
    for u in units {
        let fields = std::iter::once(u.file.as_str())
            .chain(
                u.rows
                    .iter()
                    .flat_map(|r| [r.subject.as_str(), r.object.as_str()]),
            )
            .chain(u.residuals.iter().map(|r| r.subject.as_str()));
        if let Some(f) = fields.into_iter().find(|f| bad(f)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("a tab or line break cannot be written to the store: {f:?}"),
            ));
        }
        if !u.receipt.conserved() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {:?}", u.file, u.receipt),
            ));
        }
        receipt.add(u.receipt);
        rows.extend(u.rows.iter().cloned());
        residuals.extend(u.residuals.iter().cloned());
        files.insert((u.file.clone(), u.fnv64));
        partial |= !u.diagnostics.is_empty();
    }
    fs::create_dir_all(dir)?;
    let mut out = format!(
        "#version {ROWS_VERSION}\n#schema predicate\tsubject\tobject\tgrade\tfile\tstart\tend\n"
    );
    for r in &rows {
        let (f, s, e) = r
            .site
            .as_ref()
            .map_or(("-".to_owned(), "-".to_owned(), "-".to_owned()), |s| {
                (s.file.clone(), s.start.to_string(), s.end.to_string())
            });
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{GRADE}\t{f}\t{s}\t{e}",
            r.predicate, r.subject, r.object
        );
    }
    let completeness = if partial { "PARTIAL" } else { "COMPLETE" };
    let _ = writeln!(out, "CRATE\t{crate_name}\t{completeness}\t{GRADE}\t-\t-\t-");
    fs::write(dir.join(format!("{crate_name}.rows.tsv")), out)?;

    let mut res = String::from("#version 1\n#schema reason\tsubject\n");
    for r in &residuals {
        let _ = writeln!(res, "{}\t{}", r.reason, r.subject);
    }
    fs::write(dir.join(format!("{crate_name}.residuals.tsv")), res)?;

    let mut fl = String::from("#version 1\n#schema path\tfnv64\n");
    for (p, h) in &files {
        let _ = writeln!(fl, "{p}\t{h:016x}");
    }
    fs::write(dir.join(format!("{crate_name}.files.tsv")), fl)?;
    Ok(receipt)
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn vname(corpus: &str, signature: &str, path: &str, language: &str) -> String {
    format!(
        "{{\"signature\":{},\"corpus\":{},\"root\":\"\",\"path\":{},\"language\":{}}}",
        json_str(signature),
        json_str(corpus),
        json_str(path),
        json_str(language)
    )
}

fn fact(source: &str, name: &str, value: &[u8]) -> String {
    format!(
        "{{\"source\":{source},\"fact_name\":{},\"fact_value\":{}}}",
        json_str(name),
        json_str(&b64(value))
    )
}

fn edge(source: &str, kind: &str, target: &str) -> String {
    format!(
        "{{\"source\":{source},\"edge_kind\":{},\"target\":{target},\"fact_name\":\"/\"}}",
        json_str(kind)
    )
}

/// Kythe entries for one unit, one JSON object per line, in the shape
/// `ruff_charon::kythe_entries` writes: per definition a `function` node and a
/// `defines` anchor, per call a `ref/call` anchor to the callee and `childof`
/// the caller. The unit's parsed source is emitted once as its file node.
pub fn kythe_entries(unit: &TuRelations, corpus: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut emit = |s: String| {
        if seen.insert(s.clone()) {
            out.push(s);
        }
    };
    let node = vname(corpus, "", &unit.file, "");
    emit(fact(&node, "/kythe/node/kind", b"file"));
    emit(fact(&node, "/kythe/text", &unit.source));
    for r in &unit.rows {
        let Some(s) = &r.site else { continue };
        if !matches!(r.predicate, "DEFINES" | "CALLS_RESOLVED" | "MAY_DISPATCH") {
            continue;
        }
        let a = vname(corpus, &format!("@{}:{}", s.start, s.end), &s.file, "c++");
        emit(fact(&a, "/kythe/node/kind", b"anchor"));
        emit(fact(&a, "/kythe/loc/start", s.start.to_string().as_bytes()));
        emit(fact(&a, "/kythe/loc/end", s.end.to_string().as_bytes()));
        let subject = vname(corpus, &r.subject, "", "c++");
        if r.predicate == "DEFINES" {
            emit(fact(&subject, "/kythe/node/kind", b"function"));
            emit(edge(&a, "/kythe/edge/defines", &subject));
        } else {
            let callee = vname(corpus, &r.object, "", "c++");
            emit(edge(&a, "/kythe/edge/ref/call", &callee));
            emit(edge(&a, "/kythe/edge/childof", &subject));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::clang_walker::CLANG_TEST_LOCK;

    fn harvest(name: &str, src: &str) -> TuRelations {
        let dir = std::env::temp_dir().join(format!(
            "ruff_cpp_spo_codegraph_{name}_{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}.cpp"));
        fs::File::create(&path)
            .unwrap()
            .write_all(src.as_bytes())
            .unwrap();
        let _guard = CLANG_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        relations(&path, &["-std=c++17".to_owned(), "-xc++".to_owned()], "")
            .expect("fixture parses")
    }

    fn rows<'a>(u: &'a TuRelations, predicate: &str) -> Vec<(&'a str, &'a str)> {
        u.rows
            .iter()
            .filter(|r| r.predicate == predicate)
            .map(|r| (r.subject.as_str(), r.object.as_str()))
            .collect()
    }

    const FIXTURE: &str = r"
        struct Pos {
            void do_move(int m) { last = m; }
            int last = 0;
        };
        struct Base { virtual int eval() const { return 0; } };
        enum Kind { Root, Pv };
        struct Worker {
            template<Kind K> int search(Pos& p, int d);
            int run(Pos& p, const Base& b) {
                int (*f)(int) = nullptr;
                (void)f;
                return search<Root>(p, 3) + b.eval();
            }
        };
        template<Kind K> int Worker::search(Pos& p, int d) {
            p.do_move(d);
            if (d > 0) return search<Pv>(p, d - 1);
            return 0;
        }
        int dyn(int (*f)(int)) { return f(1); }
        template<typename T> T twice(T x) { return x + x; }
        double both() { return twice(1) + twice(2.0); }
    ";

    /// Fails if function templates are skipped: `Worker::search` is defined
    /// only as a `template<Kind>`, the shape of Stockfish's `search`/`qsearch`.
    #[test]
    fn a_member_function_template_is_a_definition_with_its_calls() {
        let u = harvest("template", FIXTURE);
        let defs = rows(&u, "DEFINES");
        assert!(
            defs.iter()
                .any(|(s, _)| s.ends_with("Worker.search<Kind>(Pos &,int)")),
            "{defs:?}"
        );
        let calls = rows(&u, "CALLS_RESOLVED");
        assert!(
            calls
                .iter()
                .any(|(s, o)| s.contains("Worker.search<") && o.contains("Pos.do_move(int)")),
            "{calls:?}"
        );
    }

    /// Fails if a callee is recorded by its bare name: Codegraph joins on the
    /// qualified identity, which must match the callee's own DEFINES subject.
    #[test]
    fn a_callee_is_named_as_its_definition_names_it() {
        let u = harvest("qualified", FIXTURE);
        let defined: BTreeSet<&str> = rows(&u, "DEFINES").into_iter().map(|(s, _)| s).collect();
        let called: Vec<&str> = rows(&u, "CALLS_RESOLVED")
            .into_iter()
            .map(|(_, o)| o)
            .collect();
        assert!(!called.is_empty());
        for o in &called {
            assert!(
                defined.contains(o),
                "{o} is not a defined subject; {defined:?}"
            );
        }
    }

    /// A specialisation is the template: `twice(1)` and `twice(2.0)` call
    /// `twice<int>` and `twice<double>`, whose own names spell `twice(int)` and
    /// `twice(double)`. Both must land on the one `twice(T)` definition.
    #[test]
    fn specialisations_resolve_to_their_template() {
        let u = harvest("specialised", FIXTURE);
        let into_twice: BTreeSet<&str> = rows(&u, "CALLS_RESOLVED")
            .into_iter()
            .filter(|(s, _)| s.contains("both("))
            .map(|(_, o)| o)
            .collect();
        let defined: BTreeSet<&str> = rows(&u, "DEFINES")
            .into_iter()
            .map(|(s, _)| s)
            .filter(|s| s.contains("twice<"))
            .collect();
        assert_eq!(defined.len(), 1, "{defined:?}");
        assert_eq!(into_twice, defined, "two specialisations, one template");
    }

    /// The virtual call dispatches; the pointer call is dynamic; neither is a
    /// resolved call, and the receipt is conserved.
    #[test]
    fn virtual_and_pointer_calls_are_not_resolved_calls() {
        let u = harvest("dispatch", FIXTURE);
        assert!(
            rows(&u, "MAY_DISPATCH")
                .iter()
                .any(|(s, o)| s.contains("Worker.run(") && o.contains("Base.eval()")),
            "{:?}",
            u.rows
        );
        assert!(
            rows(&u, "UNRESOLVED_CALL")
                .iter()
                .any(|(s, o)| s.contains("dyn(") && *o == "dynamic")
        );
        assert!(u.receipt.conserved(), "{:?}", u.receipt);
        assert!(u.diagnostics.is_empty(), "{:?}", u.diagnostics);
    }

    #[test]
    fn the_store_is_byte_identical_for_the_same_input() {
        let u = harvest("store", FIXTURE);
        let a = std::env::temp_dir().join(format!("cg_store_a_{}", std::process::id()));
        let b = std::env::temp_dir().join(format!("cg_store_b_{}", std::process::id()));
        write_store(&a, "fixture", std::slice::from_ref(&u)).unwrap();
        write_store(&b, "fixture", &[u]).unwrap();
        for f in ["rows", "residuals", "files"] {
            let n = format!("fixture.{f}.tsv");
            assert_eq!(fs::read(a.join(&n)).unwrap(), fs::read(b.join(&n)).unwrap());
        }
        let rows = fs::read_to_string(a.join("fixture.rows.tsv")).unwrap();
        assert!(rows.starts_with(
            "#version 2\n#schema predicate\tsubject\tobject\tgrade\tfile\tstart\tend\n"
        ));
        assert!(rows.ends_with("CRATE\tfixture\tCOMPLETE\tCOMPILER\t-\t-\t-\n"));
    }

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(b64(b"function"), "ZnVuY3Rpb24=");
        assert_eq!(b64(b"ab"), "YWI=");
    }

    fn defined(u: &TuRelations) -> BTreeSet<&str> {
        rows(u, "DEFINES").into_iter().map(|(s, _)| s).collect()
    }

    #[test]
    fn a_call_in_one_file_joins_the_definition_in_another() {
        let a = harvest("join_a", "void f(int); void caller() { f(1); }");
        let b = harvest("join_b", "void f(int x) { (void)x; }");
        let called: BTreeSet<&str> = rows(&a, "CALLS_RESOLVED")
            .into_iter()
            .map(|(_, o)| o)
            .collect();
        assert_eq!(called, BTreeSet::from(["f(int)"]), "{:?}", a.rows);
        assert!(defined(&b).contains("f(int)"), "{:?}", b.rows);
        assert!(
            !a.rows.iter().any(|r| r.subject.contains(".cpp.")),
            "no file name in a file-scope identity: {:?}",
            a.rows
        );
    }

    #[test]
    fn internal_linkage_functions_of_two_files_stay_distinct() {
        let src = "namespace n { static void helper() {} void use_it() { helper(); } }";
        let a = harvest("static_a", src);
        let b = harvest("static_b", src);
        let helper = |u: &TuRelations| -> String {
            defined(u)
                .into_iter()
                .find(|s| s.contains("helper("))
                .expect("helper defined")
                .to_owned()
        };
        let (ha, hb) = (helper(&a), helper(&b));
        assert_ne!(ha, hb, "two files' static helpers must not merge");
        let calls: Vec<&str> = rows(&a, "CALLS_RESOLVED")
            .into_iter()
            .map(|(_, o)| o)
            .collect();
        assert_eq!(
            calls,
            vec![ha.as_str()],
            "a call names its own file's helper"
        );
        // External linkage is not file-qualified.
        assert!(defined(&a).contains("n.use_it()"), "{:?}", a.rows);
    }

    #[test]
    fn overloaded_function_templates_stay_distinct() {
        let u = harvest(
            "tpl_overload",
            "template <typename T> int pick() { return 1; }
             template <int N> int pick() { return 2; }
             int use_both() { return pick<char>() + pick<3>(); }",
        );
        let picks: BTreeSet<&str> = defined(&u)
            .into_iter()
            .filter(|s| s.contains("pick"))
            .collect();
        assert_eq!(
            picks,
            BTreeSet::from(["pick<typename>()", "pick<int>()"]),
            "{:?}",
            u.rows
        );
        let called: BTreeSet<&str> = rows(&u, "CALLS_RESOLVED")
            .into_iter()
            .map(|(_, o)| o)
            .collect();
        assert_eq!(called, picks, "each call names its own overload");
    }

    #[test]
    fn a_call_through_a_returned_function_pointer_is_dynamic() {
        let u = harvest(
            "returned_fn",
            "int leaf(int x) { return x; }
             int (*factory())(int) { return leaf; }
             int run() { return factory()(1); }",
        );
        let resolved: Vec<(&str, &str)> = rows(&u, "CALLS_RESOLVED")
            .into_iter()
            .filter(|(s, _)| s.starts_with("run("))
            .collect();
        assert_eq!(resolved, vec![("run()", "factory()")], "{:?}", u.rows);
        let dynamic = rows(&u, "UNRESOLVED_CALL")
            .into_iter()
            .filter(|(s, o)| s.starts_with("run(") && *o == "dynamic")
            .count();
        assert_eq!(dynamic, 1, "the outer call is decided at run time");
    }

    #[test]
    fn a_lambda_body_is_its_own_caller() {
        let u = harvest(
            "lambda",
            "void leaf() {}
             void outer() { auto unused = []() { leaf(); }; (void)unused; }",
        );
        let into_leaf: Vec<&str> = rows(&u, "CALLS_RESOLVED")
            .into_iter()
            .filter(|(_, o)| *o == "leaf()")
            .map(|(s, _)| s)
            .collect();
        assert_eq!(into_leaf.len(), 1, "{:?}", u.rows);
        assert!(
            into_leaf[0].contains("!lambda@"),
            "the call belongs to the lambda, not to outer: {into_leaf:?}"
        );
        assert!(defined(&u).contains(into_leaf[0]), "the lambda is defined");
    }

    #[test]
    fn a_call_to_a_named_lambda_joins_its_definition() {
        let u = harvest(
            "named_lambda",
            "int outer() { auto sq = [](int x) { return x * x; }; return sq(3); }",
        );
        let lambdas: BTreeSet<&str> = defined(&u)
            .into_iter()
            .filter(|s| s.contains("!lambda@"))
            .collect();
        assert_eq!(lambdas.len(), 1, "{:?}", u.rows);
        let called: BTreeSet<&str> = rows(&u, "CALLS_RESOLVED")
            .into_iter()
            .filter(|(s, _)| s.starts_with("outer("))
            .map(|(_, o)| o)
            .collect();
        assert_eq!(called, lambdas, "the call names the lambda's definition");
        assert!(
            !u.rows.iter().any(|r| r.object.contains("(lambda at ")),
            "no absolute closure-class name: {:?}",
            u.rows
        );
    }

    #[test]
    fn the_store_refuses_a_tab_or_line_break_in_a_field() {
        let mut u = harvest("delim", "void f() {}");
        let dir = std::env::temp_dir().join(format!("cg_delim_{}", std::process::id()));
        u.file = "bad\tname.cpp".to_owned();
        let err = write_store(&dir, "delim", &[u.clone()]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(
            !dir.join("delim.rows.tsv").exists(),
            "refused before writing"
        );
        u.file = "ok.cpp".to_owned();
        write_store(&dir, "delim", &[u]).expect("an ordinary path is written");
    }

    #[test]
    fn kythe_text_is_the_parsed_snapshot() {
        let u = harvest("snapshot", "void f() {}");
        let entries = kythe_entries(&u, "c");
        let text = entries
            .iter()
            .find(|e| e.contains("/kythe/text"))
            .expect("a text fact");
        assert!(text.contains(&b64(&u.source)), "{text}");
        assert_eq!(
            fnv64(&u.source),
            u.fnv64,
            "rows and digest share one snapshot"
        );
    }

    #[test]
    fn a_template_declared_and_defined_with_different_names_joins() {
        let a = harvest(
            "tpl_names_a",
            "template <class T> void f(T); void g() { f(1); }",
        );
        let b = harvest("tpl_names_b", "template <class U> void f(U) {}");
        let called: BTreeSet<&str> = rows(&a, "CALLS_RESOLVED")
            .into_iter()
            .map(|(_, o)| o)
            .collect();
        assert_eq!(called, BTreeSet::from(["f<typename>($0)"]), "{:?}", a.rows);
        assert!(defined(&b).contains("f<typename>($0)"), "{:?}", b.rows);
    }

    #[test]
    fn positional_renames_whole_identifiers_only() {
        let names = vec!["T".to_owned()];
        assert_eq!(positional("(const T &,Tx,T)", &names), "(const $0 &,Tx,$0)");
    }
}
