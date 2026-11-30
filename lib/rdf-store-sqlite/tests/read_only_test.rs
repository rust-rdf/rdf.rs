// This is free and unencumbered software released into the public domain.

#![cfg(feature = "std")]

use futures::TryStreamExt;
use rdf_model::{HeapQuad, HeapQuadPattern, HeapTerm};
use rdf_store_sqlite::{ReadTransaction, SqliteError, SqliteStore, Store, WriteTransaction};

fn statement(o: &str) -> HeapQuad {
    let iri = |value: &str| HeapTerm::iri(value);
    HeapQuad::new(iri("urn:s"), iri("urn:p"), iri(o), None)
}

fn refused(result: Result<(), SqliteError>) -> bool {
    matches!(result, Err(SqliteError::ReadOnly))
}

#[tokio::test]
async fn a_transaction_begun_to_read_refuses_every_write() {
    let mut store = SqliteStore::new().await.unwrap();
    let held = statement("urn:held");
    let mut tx = store.write().await.unwrap();
    tx.insert(held.clone()).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = store.read().await.unwrap();
    assert!(refused(tx.insert(statement("urn:new")).await));
    assert!(refused(tx.remove(held.clone()).await));
    assert!(refused(tx.delete(HeapQuadPattern::default()).await));
    assert!(refused(tx.clear().await));
    // Even what would change nothing.
    assert!(refused(tx.insert(held.clone()).await));
    assert!(refused(tx.remove(statement("urn:none")).await));
    // It still ends as a transaction does.
    tx.commit().await.unwrap();
    store.read().await.unwrap().rollback().await.unwrap();

    let tx = store.read().await.unwrap();
    let holding: Vec<HeapQuad> = tx
        .r#match(HeapQuadPattern::default())
        .try_collect()
        .await
        .unwrap();
    assert_eq!(holding, [held]);
}
