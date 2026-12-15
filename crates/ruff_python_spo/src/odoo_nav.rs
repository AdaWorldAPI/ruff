//! The navigation-topology harvest — the **Odoo Klickweg** (TWO shapes).
//!
//! # What this is
//!
//! The Odoo analog of the Flask/Django ([`crate::navigation`], ruff #63),
//! Rails (`ruff_ruby_spo`, ruff #62) and `WinForms` (`ruff_csharp_spo`, ruff
//! #61) `navigates_to` arms: it emits the shared [`Predicate::NavigatesTo`]
//! fact — `(source_screen, navigates_to, target_screen)` — feeding the same
//! `lance_graph_contract` screen-connectivity check
//! (`nav_is_fully_connected`).
//!
//! # Why Odoo needs its OWN shapes (the Flask arm is structurally blind here)
//!
//! Odoo's web client is a single-page app: business code never calls
//! `url_for` / `reverse` / `redirect` (measured on the real `account` addon:
//! 2 stray hits, all noise). Navigation is expressed as **window actions**
//! (`ir.actions.act_window`), and — like Rails, unlike Flask — it splits
//! across artifacts:
//!
//! - **Shape A (code-side, `.py`)** — an `action_*`-style method returns a
//!   dict literal `{'type': 'ir.actions.act_window', 'res_model': '<target>',
//!   …}`. The edge is *(defining model → `res_model`)* — "a button on this
//!   model's screen opens that model's screen". 42 such dicts in the real
//!   `account` addon.
//! - **Shape B (data-side, `.xml`)** — a `<record model=
//!   "ir.actions.act_window">` declares `res_model`, and a `<menuitem
//!   action="…"/>` wires it into the menu. The edge is *(`menu` →
//!   `res_model`)* — the synthetic `menu` root screen, giving the
//!   connectivity check its entry points (18 action-carrying view files +
//!   52 menuitems in `account`).
//! - **Shape C (data-side, `.xml`)** — a form button `<button
//!   name="%(xml_id)d" type="action">` inside an `ir.ui.view` record is a
//!   click path, as is a button named by a bare `module.xml_id`, which the
//!   web client loads directly. The reference joins the same addon-wide
//!   `act_window` map as Shape B, and the edge is *(the view's `model` → `res_model`)*, with
//!   `via = "button_action"`. An action declared `target="new"` opens a modal
//!   wizard, so its edge carries [`OdooNavEdge::popup`]; the region arm uses
//!   that to tell a wizard from in-place navigation.
//!
//! # Tier + doctrine (Inferred, closed-vocab, honest denominator)
//!
//! Shape A is **AST-based** like [`crate::navigation`] (parse with
//! `ruff_python_parser`, walk with the [`Visitor`]); Shape B is a stateful
//! line scanner in the `ruff_ruby_spo` ERB style (the XML surface is flat
//! `<record>/<field>/<menuitem>` markup — no XML dependency warranted).
//! Shape C scans the full text in document order, like
//! [`crate::odoo_views`], because real form buttons wrap their attributes
//! across lines. All shapes resolve targets against a caller-supplied closed vocabulary
//! ([`NavVocab::screens`]); every `act_window` occurrence seen — vocab member
//! or not — counts in the honest denominator
//! ([`OdooNavScanReport::raw_act_window_refs`]).
//!
//! Model names are normalized `.` → `_` (`account.move` → `account_move`),
//! matching the corpus IRI convention (`odoo:account_move`). Matching is
//! EXACT (no singular/plural tolerance): Odoo model names are canonical
//! identifiers, not route stems — `account_move` vs `account_moves` would be
//! two different models, so the Flask arm's plural tolerance would be a
//! false-positive source here, not a convenience.
//!
//! # What is NOT captured (by design, not oversight)
//!
//! - **Dynamic `res_model`** — `{'res_model': self._name}` or any non-literal
//!   value: skipped (the dict still counts in the denominator), mirroring
//!   every sibling arm's dynamic-target exclusion.
//! - **XML actions wired to neither a menuitem nor a button** — a window
//!   action returned indirectly is Shape A's job. Unwired records still count
//!   in the denominator.
//! - **Buttons on a view with no `model` field** — an extension view that
//!   only inherits its model from `inherit_id` names no source screen here;
//!   its buttons still count in the denominator.
//! - **Buttons of an extension view** (a record with `inherit_id`) — every
//!   element of its arch patches the parent, so where a button lands depends
//!   on the parent view's arch, the `inherit_id` join this arm does not
//!   resolve; they count, without an edge. A `<button>` carrying `position` is
//!   an inheritance spec, not a control, and is not counted.
//! - **`ir.actions.server` / client actions / URL actions** — different
//!   action families with different semantics; adding them is a deliberate
//!   vocabulary extension, not a default.

use std::fs;
use std::path::{Path, PathBuf};

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, Stmt};
use ruff_spo_triplet::{Predicate, Provenance, Triple};

use crate::expr_str;
use crate::navigation::NavVocab;
use crate::odoo_views::{
    attr_value, comment_ranges, simple_text_after, tag_name_boundary, tag_slice,
};

/// One Odoo navigation edge: `source` screen navigates to `target` screen.
///
/// `source`/`target` are normalized model names (`account_move`), or the
/// synthetic `"menu"` root for Shape-B menu entry points. `via` records the
/// harvest shape for provenance: `"act_window_return"` (code-side dict
/// return), `"menuitem"` (data-side menu join) or `"button_action"` (a form
/// button joined to its window action).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OdooNavEdge {
    /// The screen the edge originates from (normalized model name, or `menu`).
    pub source: String,
    /// The screen the edge opens (normalized `res_model`).
    pub target: String,
    /// Source file path relative to the scanned root (stable id, `/`-joined).
    pub file: String,
    /// The harvest shape: `"act_window_return"` / `"menuitem"` /
    /// `"button_action"`.
    pub via: String,
    /// Whether the edge opens a modal wizard rather than navigating in place:
    /// the window action declares `target` `new`. A menu entry is never a
    /// popup.
    pub popup: bool,
}

impl OdooNavEdge {
    /// Lift this edge into the shared `navigates_to` SPO triple, namespaced
    /// (`<ns>:<source>` → `<ns>:<target>`), `Inferred` tier — the same fact
    /// shape the Flask, Rails and C# arms emit.
    #[must_use]
    pub fn to_triple(&self, namespace: &str) -> Triple {
        Triple::new(
            format!("{namespace}:{}", self.source),
            Predicate::NavigatesTo,
            format!("{namespace}:{}", self.target),
            Provenance::Inferred,
        )
    }
}

/// Conservation-ledger totals for an Odoo nav scan (the honest-denominator
/// discipline — nothing drops silently).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OdooNavScanReport {
    /// Every `*.py` file found under the scanned root.
    pub py_files: usize,
    /// Every `*.xml` file found under the scanned root.
    pub xml_files: usize,
    /// Every `act_window` occurrence seen — code-side dict literals plus
    /// data-side `<record>` declarations — regardless of whether it produced
    /// an edge. The honest denominator.
    pub raw_act_window_refs: usize,
    /// Every `<button type="action">` seen inside an `ir.ui.view` record,
    /// whether or not it produced an edge (Shape C's denominator).
    pub raw_button_action_refs: usize,
    /// Files (py or xml) that produced at least one [`OdooNavEdge`].
    pub files_with_edges: usize,
}

/// Scan `<root>` for Odoo navigation edges (both shapes) and return the
/// known-screen edges. Thin wrapper over [`extract_odoo_nav_edges_with_report`].
#[must_use]
pub fn extract_odoo_nav_edges(root: &Path, vocab: &NavVocab) -> Vec<OdooNavEdge> {
    extract_odoo_nav_edges_with_report(root, vocab).0
}

/// Like [`extract_odoo_nav_edges`] but also returns the
/// [`OdooNavScanReport`] ledger.
///
/// Shape A walks every `*.py` under `root` (parse-failure files silently
/// skipped — the crate invariant); Shape B scans every `*.xml`. Results are
/// deduped by `(source, target, via)` and sorted deterministically.
#[must_use]
pub fn extract_odoo_nav_edges_with_report(
    root: &Path,
    vocab: &NavVocab,
) -> (Vec<OdooNavEdge>, OdooNavScanReport) {
    let mut report = OdooNavScanReport::default();
    let mut edges: Vec<OdooNavEdge> = Vec::new();

    let mut py_files = Vec::new();
    let mut xml_files = Vec::new();
    collect_files(root, &mut py_files, &mut xml_files);

    // ── Shape A: code-side act_window dict returns ──
    for path in &py_files {
        report.py_files += 1;
        let Ok(source) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(parsed) = ruff_python_parser::parse_module(&source) else {
            continue;
        };
        let rel = relative_path(root, path);
        let mut walker = OdooNavWalker {
            file: rel,
            vocab,
            class_model: None,
            edges: Vec::new(),
            raw_act_window_refs: 0,
        };
        walker.visit_body(&parsed.syntax().body);
        report.raw_act_window_refs += walker.raw_act_window_refs;
        if !walker.edges.is_empty() {
            report.files_with_edges += 1;
        }
        edges.append(&mut walker.edges);
    }

    // ── Shape B: data-side XML act_window records + menuitem wiring ──
    //
    // TWO passes over the whole XML set, because real addons split the
    // artifacts across files: the action `<record>`s live in per-model view
    // files while the `<menuitem>`s live in a central menu file
    // (`account_menuitem.xml` in the real account addon). A per-file join
    // would find zero menu edges — measured before this cross-file fix.
    let mut xml_contents: Vec<(String, String)> = Vec::new();
    for path in &xml_files {
        report.xml_files += 1;
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        xml_contents.push((relative_path(root, path), content));
    }
    // Pass 1 — every act_window record across all files.
    let mut actions: Vec<ActWindow> = Vec::new();
    for (_, content) in &xml_contents {
        collect_act_window_records(content, &mut actions);
    }
    report.raw_act_window_refs += actions.len();
    // Pass 2 — menuitems join against the global action map.
    // Pass 3 (Shape C) — form buttons join against the same action map.
    for (rel, content) in &xml_contents {
        let mut file_edges = scan_menuitems(content, rel, &actions, vocab);
        let (mut button_edges, buttons) = scan_button_actions(content, rel, &actions, vocab);
        report.raw_button_action_refs += buttons;
        file_edges.append(&mut button_edges);
        if !file_edges.is_empty() {
            report.files_with_edges += 1;
        }
        edges.append(&mut file_edges);
    }

    edges.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.via.cmp(&b.via))
            .then_with(|| a.popup.cmp(&b.popup))
            .then_with(|| a.file.cmp(&b.file))
    });
    edges.dedup_by(|a, b| {
        a.source == b.source && a.target == b.target && a.via == b.via && a.popup == b.popup
    });
    (edges, report)
}

/// Normalize a dotted Odoo model name to the corpus IRI convention:
/// `account.move` → `account_move`.
fn normalize_model(name: &str) -> String {
    name.replace('.', "_")
}

/// Whether a normalized target names a known screen — EXACT match (see the
/// module docs for why the Flask arm's plural tolerance is wrong for Odoo).
fn known_screen(target: &str, vocab: &NavVocab) -> bool {
    vocab.screens.iter().any(|s| s == target)
}

/// Walks a parsed module collecting Shape-A edges. Tracks the enclosing
/// class's model identity (`_name`, else first `_inherit` — the same
/// resolution rule as [`crate`]'s `resolve_name`) so a dict return inside a
/// method attributes its edge to the right source screen.
struct OdooNavWalker<'a> {
    file: String,
    vocab: &'a NavVocab,
    class_model: Option<String>,
    edges: Vec<OdooNavEdge>,
    raw_act_window_refs: usize,
}

impl<'a> Visitor<'a> for OdooNavWalker<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::ClassDef(class) = stmt {
            // Resolve this class's model identity from its body assigns.
            let saved = self.class_model.take();
            self.class_model = class_model_name(&class.body);
            walk_stmt(self, stmt);
            self.class_model = saved;
        } else {
            walk_stmt(self, stmt);
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        // An act_window dict literal is the ONE code-side shape: a Dict whose
        // 'type' key is the string 'ir.actions.act_window'. Its 'res_model'
        // string literal names the target; a non-literal res_model is a
        // dynamic target (counted, no edge).
        if let Expr::Dict(dict) = expr
            && dict_str_value(dict, "type").as_deref() == Some("ir.actions.act_window")
        {
            self.raw_act_window_refs += 1;
            if let Some(raw_target) = dict_str_value(dict, "res_model")
                && let Some(source) = &self.class_model
            {
                let target = normalize_model(&raw_target);
                if known_screen(&target, self.vocab) {
                    self.edges.push(OdooNavEdge {
                        source: source.clone(),
                        target,
                        file: self.file.clone(),
                        via: "act_window_return".to_string(),
                        popup: dict_str_value(dict, "target").as_deref() == Some("new"),
                    });
                }
            }
        }
        walk_expr(self, expr);
    }
}

/// The model identity of a class body: the `_name = '<dotted>'` string if
/// declared, else the first `_inherit` string (an `_inherit`-only extension
/// class takes its identity FROM the inherit — the [`crate`] `resolve_name`
/// rule). Normalized. `None` for a class with neither (not an Odoo model).
fn class_model_name(body: &[Stmt]) -> Option<String> {
    let mut inherit: Option<String> = None;
    for stmt in body {
        let Stmt::Assign(assign) = stmt else {
            continue;
        };
        let Some(Expr::Name(name)) = assign.targets.first() else {
            continue;
        };
        match name.id.as_str() {
            "_name" => {
                if let Some(v) = expr_str(&assign.value) {
                    return Some(normalize_model(&v));
                }
            }
            "_inherit" => {
                if inherit.is_none() {
                    inherit = match assign.value.as_ref() {
                        Expr::List(list) => list.iter().next().and_then(expr_str),
                        other => expr_str(other),
                    };
                }
            }
            _ => {}
        }
    }
    inherit.map(|v| normalize_model(&v))
}

/// The string value of a dict literal's `'<key>'` entry, if both the key and
/// the value are string literals.
fn dict_str_value(dict: &ruff_python_ast::ExprDict, key: &str) -> Option<String> {
    dict.items.iter().find_map(|item| {
        let k = item.key.as_ref()?;
        (expr_str(k)? == key).then(|| expr_str(&item.value))?
    })
}

/// One `ir.actions.act_window` record: its xml id, its normalized
/// `res_model` when declared, and whether it opens in a new window
/// (`<field name="target">new</field>`, a modal wizard).
struct ActWindow {
    id: String,
    res_model: Option<String>,
    new_window: bool,
}

/// The window action an action reference names. A module-qualified reference
/// (`mod.X`) joins on its local part, the within-addon convention.
fn find_action<'a>(actions: &'a [ActWindow], reference: &str) -> Option<&'a ActWindow> {
    let local = reference.rsplit('.').next().unwrap_or(reference);
    actions.iter().find(|a| a.id == local || a.id == reference)
}

/// Shape B, pass 1: append every `<record id="X" model=
/// "ir.actions.act_window">` block from one file into the ADDON-WIDE `actions`
/// map. Cross-file by design: real addons declare actions in per-model view
/// files and reference them from a central menu file or a form button.
fn collect_act_window_records(content: &str, actions: &mut Vec<ActWindow>) {
    // Full-text and position-ordered, like the button scan: a record header
    // or a field can wrap across lines, and a commented-out record is not a
    // declaration.
    enum Tok {
        ActionOpen(String),
        OtherRecordOpen,
        RecordClose,
        Field {
            name: Option<String>,
            text: Option<String>,
        },
    }
    let comments = comment_ranges(content);
    let mut toks: Vec<(usize, Tok)> = Vec::new();
    for (idx, _) in content.match_indices("<record") {
        if !tag_name_boundary(content, idx + "<record".len()) {
            continue;
        }
        let tag = tag_slice(content, idx);
        let tok = match attr_value(tag, "id") {
            Some(id) if attr_value(tag, "model").as_deref() == Some("ir.actions.act_window") => {
                Tok::ActionOpen(id)
            }
            _ => Tok::OtherRecordOpen,
        };
        toks.push((idx, tok));
    }
    for (idx, _) in content.match_indices("</record") {
        if tag_name_boundary(content, idx + "</record".len()) {
            toks.push((idx, Tok::RecordClose));
        }
    }
    for (idx, _) in content.match_indices("<field") {
        if !tag_name_boundary(content, idx + "<field".len()) {
            continue;
        }
        let tag = tag_slice(content, idx);
        let text = if tag.trim_end().ends_with('/') {
            None
        } else {
            simple_text_after(content, idx + tag.len())
        };
        toks.push((
            idx,
            Tok::Field {
                name: attr_value(tag, "name"),
                text,
            },
        ));
    }
    toks.retain(|(idx, _)| !comments.iter().any(|&(a, b)| a <= *idx && *idx < b));
    toks.sort_by_key(|(idx, _)| *idx);

    let mut in_record: Option<usize> = None; // index into `actions`
    for (_, tok) in toks {
        match tok {
            Tok::ActionOpen(id) => {
                actions.push(ActWindow {
                    id,
                    res_model: None,
                    new_window: false,
                });
                in_record = Some(actions.len() - 1);
            }
            // A different record kind, or a close, ends the action context.
            Tok::OtherRecordOpen | Tok::RecordClose => in_record = None,
            Tok::Field { name, text } => {
                let Some(idx) = in_record else {
                    continue;
                };
                match (name.as_deref(), text) {
                    (Some("res_model"), Some(model)) => {
                        actions[idx].res_model = Some(normalize_model(&model));
                    }
                    (Some("target"), Some(target)) if target == "new" => {
                        actions[idx].new_window = true;
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Shape B, pass 2: `<menuitem … action="X"…/>` lines in one file join
/// against the addon-wide action map (a module-qualified `action="mod.X"`
/// joins on its local part — within-addon convention). Only menu-wired
/// actions whose `res_model` is a known screen become edges (source = the
/// synthetic `menu` root).
fn scan_menuitems(
    content: &str,
    file: &str,
    actions: &[ActWindow],
    vocab: &NavVocab,
) -> Vec<OdooNavEdge> {
    let mut edges = Vec::new();
    for line in content.lines() {
        let t = line.trim();
        if t.starts_with("<menuitem")
            && let Some(action_ref) = attr_value(t, "action")
            && let Some(ActWindow {
                res_model: Some(target),
                ..
            }) = find_action(actions, &action_ref)
            && known_screen(target, vocab)
        {
            edges.push(OdooNavEdge {
                source: "menu".to_string(),
                target: target.clone(),
                file: file.to_string(),
                via: "menuitem".to_string(),
                popup: false,
            });
        }
    }
    edges
}

/// Shape C: every `<button name="%(X)d" type="action">` (or `name="module.X"`)
/// inside an `ir.ui.view` record of one file, joined against the addon-wide action map.
/// The edge runs from the view's `<field name="model">` to the action's
/// `res_model`, and is a popup when the action opens in a new window.
///
/// Returns the edges and the number of action buttons seen inside view
/// records (the denominator, edge or not). The scan is full-text and
/// position-ordered: a button's attributes routinely wrap across lines.
/// Markup inside `<!-- … -->` is skipped, because Odoo renders no commented-out
/// button. The record's model is its own `model` field, a direct child of the
/// record, whether it is declared before or after the arch; a `model` field
/// nested inside the arch never counts. Buttons are therefore resolved when the
/// record closes.
///
/// Two kinds of button count in the denominator but yield no edge:
///
/// - a button inside a relational field's subview (`<field name="line_ids">
///   <list><button …/></list></field>`), which belongs to the comodel;
/// - any button of an extension view (a record with `inherit_id`). Every
///   element of an extension's arch patches the parent (an `<xpath>`, or any
///   element carrying `position`), so where the button lands depends on the
///   parent view's arch, the `inherit_id` join this arm does not resolve: an
///   `//list` or `<group position="inside">` target may be a comodel subview
///   without saying so.
///
/// A `<button>` that itself carries `position` is an inheritance spec (it
/// replaces, moves or patches a parent button), not a rendered control, and is
/// not counted.
fn scan_button_actions(
    content: &str,
    file: &str,
    actions: &[ActWindow],
    vocab: &NavVocab,
) -> (Vec<OdooNavEdge>, usize) {
    enum Tok {
        ViewOpen,
        OtherRecordOpen,
        RecordClose,
        FieldOpen {
            model_text: Option<String>,
            inherit: bool,
            self_closing: bool,
        },
        FieldClose,
        Button {
            action_ref: Option<String>,
        },
    }

    /// The view record being scanned: its model once read, whether it is an
    /// extension (`inherit_id`), its `<field>` nesting depth (0 = a direct
    /// child of the record, 1 = inside the arch), and the action references
    /// of its base-arch buttons, resolved when the record closes.
    struct View {
        model: Option<String>,
        extension: bool,
        depth: usize,
        buttons: Vec<Option<String>>,
    }

    // A tag starting inside an XML comment is skipped.
    let comments = comment_ranges(content);
    let commented = |idx: usize| comments.iter().any(|&(a, b)| a <= idx && idx < b);

    let mut toks: Vec<(usize, Tok)> = Vec::new();
    for (idx, _) in content.match_indices("<record") {
        if !tag_name_boundary(content, idx + "<record".len()) {
            continue;
        }
        let tag = tag_slice(content, idx);
        let tok = if attr_value(tag, "model").as_deref() == Some("ir.ui.view") {
            Tok::ViewOpen
        } else {
            Tok::OtherRecordOpen
        };
        toks.push((idx, tok));
    }
    for (idx, _) in content.match_indices("</record") {
        if tag_name_boundary(content, idx + "</record".len()) {
            toks.push((idx, Tok::RecordClose));
        }
    }
    for (idx, _) in content.match_indices("<field") {
        if !tag_name_boundary(content, idx + "<field".len()) {
            continue;
        }
        let tag = tag_slice(content, idx);
        let self_closing = tag.trim_end().ends_with('/');
        let name = attr_value(tag, "name");
        let inherit = name.as_deref() == Some("inherit_id");
        let model_text = if !self_closing && name.as_deref() == Some("model") {
            simple_text_after(content, idx + tag.len())
        } else {
            None
        };
        toks.push((
            idx,
            Tok::FieldOpen {
                model_text,
                inherit,
                self_closing,
            },
        ));
    }
    // `</fieldset>` shares the prefix; only a real `</field>` closes a frame.
    for (idx, _) in content.match_indices("</field") {
        if tag_name_boundary(content, idx + "</field".len()) {
            toks.push((idx, Tok::FieldClose));
        }
    }
    for (idx, _) in content.match_indices("<button") {
        if !tag_name_boundary(content, idx + "<button".len()) {
            continue;
        }
        let tag = tag_slice(content, idx);
        // A `position` makes the button an inheritance spec, not a control.
        if attr_value(tag, "type").as_deref() != Some("action")
            || attr_value(tag, "position").is_some()
        {
            continue;
        }
        // The web client loads a `type="action"` button's name through
        // `/web/action/load`, which takes `%(xml_id)d` (resolved to an id when
        // the view loads) or a module-qualified `module.xml_id` (resolved by
        // `env.ref`). A name without a dot is an action `path` and does not
        // join a window action here.
        let action_ref = attr_value(tag, "name").and_then(|n| {
            match n.strip_prefix("%(").and_then(|r| r.strip_suffix(")d")) {
                Some(xml_id) => Some(xml_id.to_string()),
                None if n.contains('.') => Some(n),
                None => None,
            }
        });
        toks.push((idx, Tok::Button { action_ref }));
    }
    toks.retain(|(idx, _)| !commented(*idx));
    toks.sort_by_key(|(idx, _)| *idx);

    let mut edges = Vec::new();
    let mut buttons = 0usize;
    let flush = |view: View, edges: &mut Vec<OdooNavEdge>| {
        if view.extension {
            return;
        }
        for action_ref in view.buttons {
            if let Some(source) = &view.model
                && let Some(action_ref) = action_ref
                && let Some(ActWindow {
                    res_model: Some(target),
                    new_window,
                    ..
                }) = find_action(actions, &action_ref)
                && known_screen(target, vocab)
            {
                edges.push(OdooNavEdge {
                    source: source.clone(),
                    target: target.clone(),
                    file: file.to_string(),
                    via: "button_action".to_string(),
                    popup: *new_window,
                });
            }
        }
    };
    let mut view: Option<View> = None;
    for (_, tok) in toks {
        match tok {
            Tok::ViewOpen | Tok::OtherRecordOpen | Tok::RecordClose => {
                if let Some(done) = view.take() {
                    flush(done, &mut edges);
                }
                if matches!(tok, Tok::ViewOpen) {
                    view = Some(View {
                        model: None,
                        extension: false,
                        depth: 0,
                        buttons: Vec::new(),
                    });
                }
            }
            Tok::FieldOpen {
                model_text,
                inherit,
                self_closing,
            } => {
                let Some(v) = view.as_mut() else {
                    continue;
                };
                if v.depth == 0 {
                    v.extension |= inherit;
                    if v.model.is_none()
                        && let Some(text) = model_text
                    {
                        v.model = Some(normalize_model(&text));
                    }
                }
                if !self_closing {
                    v.depth += 1;
                }
            }
            Tok::FieldClose => {
                if let Some(v) = view.as_mut() {
                    v.depth = v.depth.saturating_sub(1);
                }
            }
            Tok::Button { action_ref } => {
                if let Some(v) = view.as_mut() {
                    buttons += 1;
                    // Depth 1 is the arch itself; deeper is a relational
                    // field's comodel subview.
                    if v.depth <= 1 {
                        v.buttons.push(action_ref);
                    }
                }
            }
        }
    }
    if let Some(done) = view.take() {
        flush(done, &mut edges);
    }
    (edges, buttons)
}

/// Recursively collect every `*.py` and `*.xml` file under `dir` (sorted for
/// determinism).
fn collect_files(dir: &Path, py: &mut Vec<PathBuf>, xml: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_files(&path, py, xml);
        } else if path.extension().is_some_and(|e| e == "py") {
            py.push(path);
        } else if path.extension().is_some_and(|e| e == "xml") {
            xml.push(path);
        }
    }
}

/// `path` relative to `root`, `/`-joined (a stable id, not reopened).
fn relative_path(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, rel: &str, content: &str) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn vocab(screens: &[&str]) -> NavVocab {
        NavVocab {
            screens: screens.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    const PY_ACTION: &str = r"
from odoo import models

class AccountMove(models.Model):
    _name = 'account.move'

    def action_open_lines(self):
        return {
            'type': 'ir.actions.act_window',
            'res_model': 'account.move.line',
            'view_mode': 'list',
        }

    def action_open_dynamic(self):
        return {
            'type': 'ir.actions.act_window',
            'res_model': self._name,
        }
";

    /// Shape A: the `act_window` dict return yields (defining model ->
    /// `res_model`); the dynamic-res_model dict is counted, edge-free.
    #[test]
    fn act_window_return_yields_edge_and_dynamic_is_counted_only() {
        let dir = tempdir();
        write(&dir, "models/account_move.py", PY_ACTION);
        let v = vocab(&["account_move_line"]);
        let (edges, report) = extract_odoo_nav_edges_with_report(&dir, &v);
        assert_eq!(
            edges.len(),
            1,
            "exactly the literal-res_model edge: {edges:?}"
        );
        assert_eq!(edges[0].source, "account_move");
        assert_eq!(edges[0].target, "account_move_line");
        assert_eq!(edges[0].via, "act_window_return");
        // BOTH dicts count in the honest denominator.
        assert_eq!(report.raw_act_window_refs, 2);
        cleanup(dir);
    }

    /// The edge lifts into the shared `navigates_to` SPO triple, namespaced,
    /// Inferred tier — byte-compatible with the Flask/Rails/C# arms.
    #[test]
    fn edge_lifts_to_navigates_to_triple() {
        let edge = OdooNavEdge {
            source: "account_move".into(),
            target: "account_move_line".into(),
            file: "models/account_move.py".into(),
            via: "act_window_return".into(),
            popup: false,
        };
        let t = edge.to_triple("odoo");
        assert_eq!(t.s, "odoo:account_move");
        assert_eq!(t.p, Predicate::NavigatesTo.as_str());
        assert_eq!(t.o, "odoo:account_move_line");
        let (f, c) = Provenance::Inferred.truth();
        assert!((t.f - f).abs() < f32::EPSILON && (t.c - c).abs() < f32::EPSILON);
    }

    /// An `_inherit`-only extension class takes its source identity from the
    /// inherit (the crate's `resolve_name` rule).
    #[test]
    fn inherit_only_class_resolves_source_from_inherit() {
        let dir = tempdir();
        write(
            &dir,
            "models/ext.py",
            r"
from odoo import models

class MoveExt(models.Model):
    _inherit = 'account.move'

    def action_partners(self):
        return {'type': 'ir.actions.act_window', 'res_model': 'res.partner'}
",
        );
        let v = vocab(&["res_partner"]);
        let edges = extract_odoo_nav_edges(&dir, &v);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].source, "account_move");
        assert_eq!(edges[0].target, "res_partner");
        cleanup(dir);
    }

    /// A `res_model` outside the closed vocabulary yields no edge but still
    /// counts in the denominator. Matching is EXACT — no plural tolerance.
    #[test]
    fn unknown_res_model_counts_but_yields_no_edge() {
        let dir = tempdir();
        write(&dir, "models/m.py", PY_ACTION);
        // `account_move_lines` (plural) deliberately does NOT match.
        let v = vocab(&["account_move_lines"]);
        let (edges, report) = extract_odoo_nav_edges_with_report(&dir, &v);
        assert!(
            edges.is_empty(),
            "exact matching must reject the plural: {edges:?}"
        );
        assert_eq!(report.raw_act_window_refs, 2);
        cleanup(dir);
    }

    const XML_ACTION: &str = r#"<?xml version="1.0"?>
<odoo>
    <record id="action_move_out_invoice" model="ir.actions.act_window">
        <field name="name">Invoices</field>
        <field name="res_model">account.move</field>
        <field name="view_mode">list,form</field>
    </record>
    <record id="view_move_form" model="ir.ui.view">
        <field name="model">account.move</field>
    </record>
    <menuitem id="menu_invoices" action="action_move_out_invoice" parent="menu_finance"/>
    <menuitem id="menu_orphan" action="action_not_declared_here"/>
</odoo>
"#;

    /// Shape B: the menuitem joins its `act_window` record -> (menu ->
    /// `res_model`). The ir.ui.view record does NOT leak into the `act_window`
    /// context; the orphan menuitem (unknown action id) yields nothing.
    #[test]
    fn xml_menuitem_joins_act_window_record() {
        let dir = tempdir();
        write(&dir, "views/account_move_views.xml", XML_ACTION);
        let v = vocab(&["account_move"]);
        let (edges, report) = extract_odoo_nav_edges_with_report(&dir, &v);
        assert_eq!(edges.len(), 1, "{edges:?}");
        assert_eq!(edges[0].source, "menu");
        assert_eq!(edges[0].target, "account_move");
        assert_eq!(edges[0].via, "menuitem");
        // Exactly ONE act_window record in the denominator (the ir.ui.view
        // record is a different kind).
        assert_eq!(report.raw_act_window_refs, 1);
        assert_eq!(report.xml_files, 1);
        cleanup(dir);
    }

    /// The menuitem→record join is CROSS-FILE: real addons declare actions in
    /// per-model view files and the menuitems in a central menu file (the
    /// account addon's `account_menuitem.xml`). A per-file join measured ZERO
    /// menu edges on the real addon — this pins the cross-file fix.
    #[test]
    fn menuitem_joins_record_declared_in_another_file() {
        let dir = tempdir();
        write(
            &dir,
            "views/account_move_views.xml",
            r#"<odoo>
    <record id="action_move_journal_line" model="ir.actions.act_window">
        <field name="res_model">account.move</field>
    </record>
</odoo>
"#,
        );
        write(
            &dir,
            "views/account_menuitem.xml",
            r#"<odoo>
    <menuitem id="menu_action_move" action="action_move_journal_line"/>
</odoo>
"#,
        );
        let v = vocab(&["account_move"]);
        let (edges, report) = extract_odoo_nav_edges_with_report(&dir, &v);
        assert_eq!(edges.len(), 1, "{edges:?}");
        assert_eq!(edges[0].source, "menu");
        assert_eq!(edges[0].target, "account_move");
        assert_eq!(edges[0].via, "menuitem");
        assert_eq!(report.xml_files, 2);
        cleanup(dir);
    }

    /// A module-qualified menuitem action ref (`action="account.X"`) joins on
    /// its local part.
    #[test]
    fn module_qualified_action_ref_joins_on_local_part() {
        let dir = tempdir();
        write(
            &dir,
            "views/v.xml",
            r#"<odoo>
    <record id="action_x" model="ir.actions.act_window">
        <field name="res_model">res.partner</field>
    </record>
    <menuitem id="m" action="account.action_x"/>
</odoo>
"#,
        );
        let v = vocab(&["res_partner"]);
        let edges = extract_odoo_nav_edges(&dir, &v);
        assert_eq!(edges.len(), 1, "{edges:?}");
        assert_eq!(edges[0].target, "res_partner");
        cleanup(dir);
    }

    const XML_FORM_BUTTONS: &str = r#"<odoo>
    <record id="view_move_form" model="ir.ui.view">
        <field name="name">account.move.form</field>
        <field name="model">account.move</field>
        <field name="arch" type="xml">
            <form>
                <header>
                    <button name="%(action_view_account_move_reversal)d" string="Reverse Entry"
                            type="action" groups="account.group_account_invoice"
                            invisible="state != 'posted'"/>
                    <button name="%(account.action_move_line_list)d"
                            type="action" string="Lines"/>
                    <button name="action_post" type="object" string="Post"/>
                    <button name="%(action_not_declared)d" type="action"/>
                    <button name="account.server_action_x" type="action"/>
                </header>
                <field name="partner_id"/>
            </form>
        </field>
    </record>
    <record id="view_move_ext" model="ir.ui.view">
        <field name="inherit_id" ref="view_move_form"/>
        <field name="arch" type="xml">
            <button name="%(action_view_account_move_reversal)d" type="action"/>
        </field>
    </record>
    <record id="data_not_a_view" model="res.partner">
        <button name="%(action_view_account_move_reversal)d" type="action"/>
    </record>
</odoo>
"#;

    const XML_WINDOW_ACTIONS: &str = r#"<odoo>
    <record id="action_view_account_move_reversal" model="ir.actions.act_window">
        <field name="res_model">account.move.reversal</field>
        <field name="view_mode">form</field>
        <field name="target">new</field>
    </record>
    <record id="action_move_line_list" model="ir.actions.act_window">
        <field name="res_model">account.move.line</field>
        <field name="target">current</field>
    </record>
</odoo>
"#;

    /// Shape C: a form button `%(xml_id)d` joins its window action declared
    /// in another file, even when the button's attributes wrap across lines.
    /// `target="new"` makes the edge a popup; an in-place action does not.
    #[test]
    fn form_button_joins_its_window_action_and_marks_wizards_as_popups() {
        let dir = tempdir();
        write(&dir, "views/account_move_views.xml", XML_FORM_BUTTONS);
        write(
            &dir,
            "wizard/account_move_reversal_view.xml",
            XML_WINDOW_ACTIONS,
        );
        let v = vocab(&["account_move_reversal", "account_move_line"]);
        let (edges, report) = extract_odoo_nav_edges_with_report(&dir, &v);
        let shown: Vec<String> = edges
            .iter()
            .map(|e| format!("{} -> {} [{}] popup={}", e.source, e.target, e.via, e.popup))
            .collect();
        assert_eq!(
            shown,
            [
                "account_move -> account_move_line [button_action] popup=false",
                "account_move -> account_move_reversal [button_action] popup=true",
            ],
        );
        // Four action buttons in the base view plus one in the extension view
        // count; the `type="object"` button and the button outside any view
        // record do not. The extension view has no model field, so its button
        // counts without an edge; so do the undeclared and the server action.
        assert_eq!(report.raw_button_action_refs, 5);
        cleanup(dir);
    }

    /// Shape C also takes a button named by a module-qualified xml id without
    /// the `%(…)d` wrapper, as the web client loads that name directly. A
    /// dotted name that is not a window action, and an undotted name (an
    /// action path), count without an edge.
    #[test]
    fn bare_module_qualified_button_name_joins_its_window_action() {
        let dir = tempdir();
        write(
            &dir,
            "views/account_account_views.xml",
            r#"<odoo>
    <record id="view_account_form" model="ir.ui.view">
        <field name="model">account.account</field>
        <field name="arch" type="xml">
            <form>
                <button class="oe_stat_button" name="account.action_move_line_list"
                        type="action" icon="fa-bars"/>
                <button name="account.server_action_x" type="action"/>
                <button name="action_move_line_list" type="action"/>
            </form>
        </field>
    </record>
</odoo>
"#,
        );
        write(&dir, "views/actions.xml", XML_WINDOW_ACTIONS);
        let v = vocab(&["account_move_line"]);
        let (edges, report) = extract_odoo_nav_edges_with_report(&dir, &v);
        let shown: Vec<String> = edges
            .iter()
            .map(|e| format!("{} -> {} [{}] popup={}", e.source, e.target, e.via, e.popup))
            .collect();
        assert_eq!(
            shown,
            ["account_account -> account_move_line [button_action] popup=false"],
        );
        assert_eq!(report.raw_button_action_refs, 3);
        cleanup(dir);
    }

    /// Shape C reads the record's own `model` field wherever it sits: after
    /// the arch it still names the source, while a `model` field nested inside
    /// the arch never does. A commented-out button is neither an edge nor
    /// counted, a `>` inside a quoted attribute does not end the tag, and a
    /// button in a relational field's subview or in an extension view yields
    /// no edge, and a `<button position=…>` spec is not counted.
    #[test]
    fn button_source_is_the_records_own_model_and_comments_are_skipped() {
        let dir = tempdir();
        write(
            &dir,
            "views/v.xml",
            r#"<odoo>
    <record id="view_after" model="ir.ui.view">
        <field name="arch" type="xml">
            <form>
                <button invisible="amount > 0" name="%(action_view_account_move_reversal)d"
                        type="action"/>
                <button name='%(action_move_line_list)d' type='action'/>
                <field name="line_ids">
                    <list>
                        <button name="%(action_partner_list)d" type="action"/>
                    </list>
                    <form>
                        <fieldset></fieldset>
                        <button name="%(action_partner_list)d" type="action"/>
                    </form>
                </field>
                <!-- <button name="%(action_move_line_list)d" type="action"/> -->
            </form>
        </field>
        <field name="model">account.move</field>
    </record>
    <record id="view_ext_locator" model="ir.ui.view">
        <field name="model">account.move</field>
        <field name="inherit_id" ref="view_after"/>
        <field name="arch" type="xml">
            <field name="partner_id" position="after">
                <button name="%(action_partner_list)d" type="action"/>
            </field>
            <xpath expr="//list" position="inside">
                <button name="%(action_partner_list)d" type="action"/>
            </xpath>
            <xpath expr="//field[@name='partner_id']" position="after">
                <button name="%(action_partner_list)d" type="action"/>
            </xpath>
            <group name="lines_group" position="inside">
                <button name="%(action_partner_list)d" type="action"/>
            </group>
            <button name="%(action_partner_list)d" type="action" position="replace"/>
        </field>
    </record>
    <record id="view_nested_model" model="ir.ui.view">
        <field name="arch" type="xml">
            <form>
                <field name="model">res.partner</field>
                <button name="%(action_move_line_list)d" type="action"/>
            </form>
        </field>
    </record>
</odoo>
"#,
        );
        write(&dir, "wizard/actions.xml", XML_WINDOW_ACTIONS);
        write(
            &dir,
            "views/partner_actions.xml",
            r#"<odoo>
    <record id="action_partner_list" model="ir.actions.act_window">
        <field name="res_model">res.partner</field>
    </record>
</odoo>
"#,
        );
        let v = vocab(&["account_move_reversal", "account_move_line", "res_partner"]);
        let (edges, report) = extract_odoo_nav_edges_with_report(&dir, &v);
        let shown: Vec<String> = edges
            .iter()
            .map(|e| format!("{} -> {} [{}]", e.source, e.target, e.via))
            .collect();
        // Every res_partner button sits in a comodel subview, in an extension
        // view, or is itself a `position` spec: none is a resolved
        // account.move click path, so no edge reaches res_partner.
        assert!(
            !shown
                .iter()
                .any(|e| e.ends_with("res_partner [button_action]")),
            "{shown:?}"
        );
        assert_eq!(
            shown,
            [
                "account_move -> account_move_line [button_action]",
                "account_move -> account_move_reversal [button_action]",
            ],
            "the single-quoted button joins like the double-quoted one"
        );
        // Counted: the model-after-arch buttons (one single-quoted), the
        // comodel subviews' two
        // buttons (one after a `<fieldset>`), the extension's four buttons (field locator, two XPaths, group
        // shorthand) and the nested-model view's button. Not counted: the
        // commented-out button and the `position="replace"` spec.
        assert_eq!(report.raw_button_action_refs, 9);
        cleanup(dir);
    }

    /// Window actions are read full-text, like buttons: a wrapped,
    /// single-quoted record whose `target` text sits on its own line still
    /// opens a popup, and a commented-out record declares nothing.
    #[test]
    fn action_records_are_read_full_text_and_comments_declare_nothing() {
        let dir = tempdir();
        write(
            &dir,
            "wizard/actions.xml",
            r#"<odoo>
    <record id='action_wrapped'
            model='ir.actions.act_window'>
        <field name="res_model">
            account.move.reversal
        </field>
        <field name="target">
            new
        </field>
    </record>
    <!--
    <record id="action_commented" model="ir.actions.act_window">
        <field name="res_model">res.partner</field>
    </record>
    -->
</odoo>
"#,
        );
        write(
            &dir,
            "views/v.xml",
            r#"<odoo>
    <record id="view_form" model="ir.ui.view">
        <field name="model">account.move</field>
        <field name="arch" type="xml">
            <form>
                <button name="%(action_wrapped)d" type="action"/>
                <button name="%(action_commented)d" type="action"/>
            </form>
        </field>
    </record>
</odoo>
"#,
        );
        let v = vocab(&["account_move_reversal", "res_partner"]);
        let (edges, report) = extract_odoo_nav_edges_with_report(&dir, &v);
        let shown: Vec<String> = edges
            .iter()
            .map(|e| format!("{} -> {} popup={}", e.source, e.target, e.popup))
            .collect();
        assert_eq!(shown, ["account_move -> account_move_reversal popup=true"]);
        assert_eq!(
            report.raw_act_window_refs, 1,
            "the commented record is not declared"
        );
        cleanup(dir);
    }

    /// An attribute value that contains attribute-like text never answers for
    /// another attribute, and a name matches only whole.
    #[test]
    fn attr_value_walks_attributes_outside_quoted_values() {
        use crate::odoo_views::attr_value;
        let tag = r#"<field string="Use name='alias' here" xname="no" name='partner_id'/"#;
        assert_eq!(attr_value(tag, "name").as_deref(), Some("partner_id"));
        assert_eq!(
            attr_value(tag, "string").as_deref(),
            Some("Use name='alias' here")
        );
        assert_eq!(attr_value(tag, "xname").as_deref(), Some("no"));
        assert_eq!(attr_value(tag, "missing"), None);
        assert_eq!(
            attr_value(r#"<button name="%(go)d" type="action""#, "type").as_deref(),
            Some("action")
        );
    }

    /// Shape A: a code-side window action returned with `'target': 'new'` is
    /// a popup too; without it, the edge navigates in place.
    #[test]
    fn act_window_return_with_target_new_is_a_popup() {
        let dir = tempdir();
        write(
            &dir,
            "models/m.py",
            r"
from odoo import models

class AccountMove(models.Model):
    _name = 'account.move'

    def action_reverse(self):
        return {'type': 'ir.actions.act_window', 'res_model': 'account.move.reversal', 'target': 'new'}

    def action_lines(self):
        return {'type': 'ir.actions.act_window', 'res_model': 'account.move.line'}
",
        );
        let v = vocab(&["account_move_reversal", "account_move_line"]);
        let edges = extract_odoo_nav_edges(&dir, &v);
        let popup = |t: &str| edges.iter().find(|e| e.target == t).map(|e| e.popup);
        assert_eq!(popup("account_move_reversal"), Some(true));
        assert_eq!(popup("account_move_line"), Some(false));
        cleanup(dir);
    }

    // ── tiny tempdir helpers (no dev-dep; mirrors sibling test style) ──
    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "odoo_nav_test_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: PathBuf) {
        let _ = fs::remove_dir_all(dir);
    }
}
