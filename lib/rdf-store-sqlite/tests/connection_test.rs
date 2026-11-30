// This is free and unencumbered software released into the public domain.

#![cfg(feature = "std")]

use futures::TryStreamExt;
use rdf_model::{HeapQuad, HeapQuadPattern, HeapTerm};
use rdf_store_sqlite::{ReadTransaction, SqliteStore, Store, WriteTransaction};

fn statement() -> HeapQuad {
    let iri = |value: &str| HeapTerm::iri(value);
    HeapQuad::new(iri("urn:s"), iri("urn:p"), iri("urn:o"), None)
}

/// How many statements hold, and how many rows the application's own table
/// has.
async fn counts(store: &mut SqliteStore) -> (usize, i64) {
    let tx = store.read().await.unwrap();
    let statements: Vec<HeapQuad> = tx
        .r#match(HeapQuadPattern::default())
        .try_collect()
        .await
        .unwrap();
    let sql = "SELECT count(*) FROM app_note";
    let mut rows = tx.connection().query(sql, ()).await.unwrap();
    let notes = rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap();
    (statements.len(), notes)
}

#[tokio::test]
async fn an_application_writes_its_own_tables_within_a_transaction() {
    let mut store = SqliteStore::new().await.unwrap();
    let tx = store.write().await.unwrap();
    let sql = "CREATE TABLE app_note (note text NOT NULL)";
    tx.connection().execute(sql, ()).await.unwrap();
    tx.commit().await.unwrap();

    // What the application writes goes with the store's changes: rolled
    // back with them, and committed with them.
    let sql = "INSERT INTO app_note (note) VALUES ('added')";
    let mut tx = store.write().await.unwrap();
    tx.insert(statement()).await.unwrap();
    tx.connection().execute(sql, ()).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(counts(&mut store).await, (0, 0));

    let mut tx = store.write().await.unwrap();
    tx.insert(statement()).await.unwrap();
    tx.connection().execute(sql, ()).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(counts(&mut store).await, (1, 1));
}
