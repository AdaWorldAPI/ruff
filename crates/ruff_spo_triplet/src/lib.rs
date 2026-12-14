//! `ruff_spo_triplet` — language-agnostic SPO triplet expansion.
//!
//! # What this crate is
//!
//! A tiny, zero-logic-duplication core that turns a neutral
//! [`ModelGraph`] intermediate representation into deterministic
//! NARS-weighted SPO triples ([`Triple`]), serialised as ndjson that loads
//! directly into the `lance_graph` SPO store.
//!
//! It exists so that **business logic extracted from different source
//! languages produces the same ontology graph**. Four frontends fill the IR
//! directly — `ruff_python_spo` (Odoo), `ruff_ruby_spo` (OpenProject/Rails),
//! `ruff_sqlalchemy_spo` (Flask-SQLAlchemy) and `ruff_cpp_spo` (C++ via
//! libclang) — and each one:
//!
//! 1. parses its own AST,
//! 2. fills a [`ModelGraph`] (the only language-specific work), and
//! 3. calls [`expand`] + [`ndjson::to_ndjson`].
//!
//! `ruff_csharp_spo` joins one step later: Roslyn is .NET-only, so its parse
//! runs out of process and writes [`Triple`] ndjson directly. Its seam is the
//! ndjson contract rather than the IR, which is why it does not name
//! [`ModelGraph`] anywhere.
//!
//! Note for anyone following an older version of this paragraph: it named
//! `ruff_python_dto_check` as the Python frontend, and Ruby as future work.
//! Neither is so. `ruff_python_dto_check` is a separate harvester with its own
//! JSON bundle schema; it does not depend on this crate and never builds a
//! [`ModelGraph`]. `ruff_ruby_spo` is not future — the recipe codebook calls
//! it the reference frontend.
//!
//! The triple vocabulary, the provenance/truth calibration, and the IRI
//! shape live here once. A new language is a new frontend, not a new
//! ontology.
//!
//! ```text
//!   Python AST ─┐
//!   Ruby AST   ─┤
//!   C++ AST    ─┼─► ModelGraph (IR) ─► expand() ─► Vec<Triple> ─► ndjson ─► SPO store
//!   SQLAlchemy ─┘        ▲                  ▲            ▲            ▲
//!                   language-specific   THIS CRATE   THIS CRATE       │
//!   C# (Roslyn, out of process) ──────────────────────────────────────┘
//! ```
//!
//! # The triple schema
//!
//! | predicate            | subject            | object             | provenance     |
//! | ---                  | ---                | ---                | ---            |
//! | `rdf:type`           | `ns:model`         | `ogit:ObjectType`  | Structural     |
//! | `rdf:type`           | `ns:model.field`   | `ogit:Property`    | Structural     |
//! | `rdf:type`           | `ns:model.fn`      | `ogit:Function`    | Structural     |
//! | `has_function`       | `ns:model`         | `ns:model.fn`      | Structural     |
//! | `emitted_by`         | `ns:model.field`   | `ns:model.fn`      | Authoritative  |
//! | `depends_on`         | `ns:model.field`   | `ns:model.<dep>`   | Authoritative  |
//! | `reads_field`        | `ns:model.fn`      | `ns:model.field`   | Inferred       |
//! | `raises`             | `ns:model.fn`      | `exc:<Type>`       | Authoritative  |
//! | `traverses_relation` | `ns:model.fn`      | `ns:model.<rel>`   | Inferred       |
//!
//! See `SPO_TRIPLET_EXTRACTION.md` (this crate's root) for the full
//! methodology, the "a + b → c through d" query it enables, and the
//! step-by-step guide to writing a new language frontend (incl. the
//! `OpenProject` Ruby/Rails mapping).
//!
//! # Why these and not RDF libraries
//!
//! The vocabulary is closed and tiny. A full RDF/OWL stack would add
//! hundreds of dependencies to express seven predicates. This crate is
//! `serde` + `serde_json` only — the same zero-dep ethos as
//! `lance_graph_contract`.

mod codebook;
mod concept_split;
mod corpus;
mod exam_config;
mod expand;
mod ir;
mod nav_digest;
mod ndjson;
mod quad;
mod reassemble;
mod recipe;
mod region;
mod role;
mod structured_names;
mod surface_schema;
mod triple;

pub use codebook::{CodebookBinding, CodebookCheck, check_model_graph, concept_key};
pub use concept_split::{
    ConceptConvention, RekeyOutcome, ResidualMethod, ResidualReason, SplitName, rekey_model,
    split_method_name, tokenize_method_name,
};
pub use corpus::{group_functions, reassemble_model_graph};
pub use exam_config::{ExamConfig, parse};
pub use expand::expand;
pub use ir::{
    ActsAs, AssocDecl, AssocKind, AttrDecl, AttrKind, Callback, ConcernKind, ConcernRef,
    ConstexprKind, CppAccess, CppBase, CppField, CppFriend, CppMacroUse, CppMethod,
    CppRefQualifier, CppStaticAssert, CppTemplate, CppTemplateKind, Delegation, DslCall, DynMethod,
    EnumForm, EnumVariants, Field, Function, GemDsl, GemKind, Model, ModelGraph, NoColumn,
    OptionSplat, ScopeDecl, ScopeKind, StiInfo, SuperCall, SuperCallKind, UsingRef, Validation,
    ValidationKind,
};
pub use nav_digest::build_nav_digest;
pub use ndjson::{ParseError, from_ndjson, to_ndjson};
pub use quad::{MenuQuad, PurposeRole, PurposeRule, classify_purpose};
pub use reassemble::{cpp_projection, reassemble};
pub use recipe::{BodyFacts, RecipeCentroid, classify, is_recoverable};
pub use region::{RegionFact, RegionSubject, region_triples};
pub use role::{PredicateRole, RoleCensus, role_census};
pub use structured_names::{
    NameGrammar, StructuredName, Tier, parse_structured_name, part_of_edges,
};
pub use surface_schema::{SchemaSurface, SurfaceConvention, SurfaceKind, classify_surface};
pub use triple::{EntityKind, Predicate, Provenance, Triple};

#[cfg(test)]
mod integration_tests {
    use super::*;

    /// End-to-end: build a two-model graph, expand, serialise, parse back.
    #[test]
    fn two_model_graph_round_trips_through_ndjson() {
        let mut graph = ModelGraph::new("openproject");
        graph.models.push(Model {
            name: "WorkPackage".to_string(),
            fields: vec![Field {
                name: "total_hours".to_string(),
                depends_on: vec!["time_entries.hours".to_string()],
                emitted_by: Some("compute_total_hours".to_string()),
                ..Default::default()
            }],
            functions: vec![Function {
                name: "compute_total_hours".to_string(),
                reads: vec!["status".to_string()],
                raises: vec!["ActiveRecord::RecordInvalid".to_string()],
                traverses: vec!["time_entries".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        });
        graph.models.push(Model::new("Project"));

        let triples = expand(&graph);
        let text = to_ndjson(&triples);
        let parsed = from_ndjson(&text).expect("round-trips");
        assert_eq!(parsed, triples);

        // The Ruby exception namespacing survives.
        assert!(
            triples
                .iter()
                .any(|t| t.p == "raises" && t.o == "exc:ActiveRecord::RecordInvalid")
        );
        // Both models classified.
        assert_eq!(
            triples
                .iter()
                .filter(|t| t.p == "rdf:type" && t.o == "ogit:ObjectType")
                .count(),
            2
        );
    }
}
