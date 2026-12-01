// This is free and unencumbered software released into the public domain.

#![cfg(feature = "std")]

use futures::TryStreamExt;
use rdf_model::{HeapQuad, HeapQuadPattern, HeapTerm, QuadPattern, StatementPattern};
use rdf_store_sqlite::{ReadTransaction, SqliteStore, Store, WriteTransaction};

/// Statements in the default graph and in two named graphs, with objects
/// of every kind that the store holds apart: nodes, strings, and numbers.
fn statements() -> Vec<HeapQuad> {
    let iri = |value: &str| HeapTerm::iri(value);
    let objects = [
        iri("urn:o"),
        HeapTerm::bnode("b"),
        HeapTerm::string("x"),
        HeapTerm::typed_literal("1", xsd::INTEGER),
    ];
    let mut statements = Vec::new();
    for graph in [None, Some(iri("urn:g")), Some(HeapTerm::bnode("h"))] {
        for (s, p) in [("urn:s", "urn:p"), ("urn:s", "urn:q"), ("urn:t", "urn:p")] {
            for o in &objects {
                statements.push(HeapQuad::new(iri(s), iri(p), o.clone(), graph.clone()));
            }
        }
    }
    statements
}

#[tokio::test]
async fn matches_as_the_model_does_whatever_terms_are_bound() {
    let mut store = SqliteStore::new().await.unwrap();
    let statements = statements();
    let mut tx = store.write().await.unwrap();
    for statement in &statements {
        tx.insert(statement.clone()).await.unwrap();
    }
    tx.commit().await.unwrap();

    let iri = |value: &str| Some(HeapTerm::iri(value));
    // Each slot unbound, bound to a term that the store holds, or bound to
    // one that it has never held.
    let subjects = [None, iri("urn:s"), iri("urn:none")];
    let predicates = [None, iri("urn:p"), iri("urn:none")];
    let objects = [
        None,
        iri("urn:o"),
        Some(HeapTerm::bnode("b")),
        Some(HeapTerm::string("x")),
        Some(HeapTerm::typed_literal("1", xsd::INTEGER)),
        Some(HeapTerm::string("none")),
        iri("urn:none"),
    ];
    let graphs = [
        None,
        Some(HeapTerm::DefaultGraph),
        iri("urn:g"),
        Some(HeapTerm::bnode("h")),
        iri("urn:none"),
    ];
    let tx = store.read().await.unwrap();
    for s in &subjects {
        for p in &predicates {
            for o in &objects {
                for g in &graphs {
                    let pattern: HeapQuadPattern =
                        QuadPattern::new(s.clone(), p.clone(), o.clone(), g.clone());
                    let mut expected: Vec<HeapQuad> = statements
                        .iter()
                        .filter(|statement| pattern.matches_statement(*statement))
                        .cloned()
                        .collect();
                    expected.sort();
                    let mut found: Vec<HeapQuad> =
                        tx.r#match(pattern.clone()).try_collect().await.unwrap();
                    found.sort();
                    assert_eq!(found, expected, "{s:?} {p:?} {o:?} {g:?}");
                }
            }
        }
    }
}
