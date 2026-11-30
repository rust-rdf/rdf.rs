// This is free and unencumbered software released into the public domain.

#![cfg(feature = "std")]

use futures::TryStreamExt;
use rdf_model::{DEFAULT_GRAPH, DEFAULT_GRAPH_URN, HeapQuad, HeapQuadPattern, HeapTerm};
use rdf_store_sqlite::{ReadTransaction, SqliteError, SqliteStore, Store, WriteTransaction};

#[tokio::test]
async fn default_graph_matching_is_explicit_and_named_graph_writes_are_rejected() {
    let mut store = SqliteStore::new().await.unwrap();
    let mut tx = store.write().await.unwrap();
    let quad = HeapQuad::new(
        HeapTerm::iri("urn:s"),
        HeapTerm::iri("urn:p"),
        HeapTerm::string("o"),
        Some(DEFAULT_GRAPH.into()),
    );
    tx.insert(quad.clone()).await.unwrap();
    assert_eq!(
        tx.count(HeapQuadPattern::with_default_context())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        tx.r#match(quad.to_quad_pattern())
            .try_collect::<Vec<_>>()
            .await
            .unwrap(),
        vec![quad.clone()]
    );
    let named = quad.with_context(HeapTerm::iri(DEFAULT_GRAPH_URN));
    assert!(!tx.contains(named.to_quad_pattern()).await.unwrap());
    assert!(matches!(
        tx.insert(named).await,
        Err(SqliteError::UnsupportedNamedGraph)
    ));
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn blank_nodes_keep_their_kind_and_identifier() {
    let mut store = SqliteStore::new().await.unwrap();
    let mut tx = store.write().await.unwrap();
    let quads = [
        HeapQuad::new(
            HeapTerm::bnode("b0"),
            HeapTerm::iri("urn:p"),
            HeapTerm::bnode("b1"),
            None,
        ),
        HeapQuad::new(
            HeapTerm::bnode("b1"),
            HeapTerm::iri("urn:p"),
            HeapTerm::string("o"),
            None,
        ),
        // An IRI that is spelled as a blank node identifier is still an IRI.
        HeapQuad::new(
            HeapTerm::iri("b0"),
            HeapTerm::iri("urn:p"),
            HeapTerm::iri("b1"),
            None,
        ),
    ];
    for quad in &quads {
        tx.insert(quad.clone()).await.unwrap();
    }
    let mut found = tx
        .r#match(HeapQuadPattern::default())
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    found.sort();
    let mut expected = quads.to_vec();
    expected.sort();
    assert_eq!(found, expected);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn statements_that_cannot_be_held_as_given_are_refused() {
    use rdf_model::BaseDirection;

    let mut store = SqliteStore::new().await.unwrap();
    let mut tx = store.write().await.unwrap();
    let quad = |s, p, o| HeapQuad::new(s, p, o, None);
    let (iri, string) = (HeapTerm::iri, HeapTerm::string);

    let literal_subject = quad(string("s"), iri("urn:p"), iri("urn:o"));
    assert!(matches!(
        tx.insert(literal_subject).await,
        Err(SqliteError::InvalidLiteralTerm)
    ));
    for predicate in [HeapTerm::bnode("p"), string("p")] {
        assert!(matches!(
            tx.insert(quad(iri("urn:s"), predicate, iri("urn:o"))).await,
            Err(SqliteError::InvalidPredicateTerm)
        ));
    }
    let marker_subject = quad(DEFAULT_GRAPH.into(), iri("urn:p"), iri("urn:o"));
    assert!(matches!(
        tx.insert(marker_subject).await,
        Err(SqliteError::InvalidDefaultGraphTerm)
    ));
    let directional = HeapTerm::tagged_string_with_dir("o", "ar", BaseDirection::Rtl);
    assert!(matches!(
        tx.insert(quad(iri("urn:s"), iri("urn:p"), directional))
            .await,
        Err(SqliteError::UnsupportedBaseDirection)
    ));

    // Nothing was stored, nor did anything panic.
    assert!(tx.is_empty().await.unwrap());
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn literals_come_back_as_they_were_spelled() {
    let mut store = SqliteStore::new().await.unwrap();
    let mut tx = store.write().await.unwrap();
    let quad = |o| HeapQuad::new(HeapTerm::iri("urn:s"), HeapTerm::iri("urn:p"), o, None);
    let literals = [
        HeapTerm::string("a"),
        HeapTerm::typed_literal("a", xsd::STRING),
        HeapTerm::tagged_string("a", "en"),
        // Spellings that are not canonical, which parsing would lose.
        HeapTerm::typed_literal("01", xsd::INTEGER),
        HeapTerm::typed_literal("2026-01-02+00:00", xsd::DATE),
        HeapTerm::typed_literal("2026-01-02Z", xsd::DATE),
        // Nor is an ill-typed literal turned away or changed.
        HeapTerm::typed_literal("one", xsd::INTEGER),
    ];
    for literal in &literals {
        tx.insert(quad(literal.clone())).await.unwrap();
    }
    let mut found = tx
        .r#match(HeapQuadPattern::default())
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    found.sort();
    let mut expected: Vec<_> = literals.iter().cloned().map(quad).collect();
    expected.sort();
    assert_eq!(found, expected);

    // A typed value is held by its canonical spelling, and found by it.
    let value = quad(HeapTerm::typed_value(42i64));
    tx.insert(value.clone()).await.unwrap();
    assert!(tx.contains(value.to_quad_pattern()).await.unwrap());
    assert_eq!(
        tx.r#match(value.to_quad_pattern())
            .try_collect::<Vec<_>>()
            .await
            .unwrap(),
        vec![quad(HeapTerm::typed_literal("42", xsd::LONG))]
    );
    tx.rollback().await.unwrap();
}
