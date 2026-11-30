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

#[tokio::test]
async fn a_transaction_begun_to_read_lets_no_change_through_its_connection() {
    let mut store = SqliteStore::new().await.unwrap();
    let tx = store.write().await.unwrap();
    let sql = "CREATE TABLE app_note (note text NOT NULL)";
    tx.connection().execute(sql, ()).await.unwrap();
    tx.commit().await.unwrap();

    let sql = "INSERT INTO app_note (note) VALUES ('added')";
    let tx = store.read().await.unwrap();
    assert!(tx.connection().execute(sql, ()).await.is_err());
    tx.commit().await.unwrap();

    // A transaction begun to write changes the database again, after one
    // begun to read that was dropped unfinished, too.
    drop(store.read().await.unwrap());
    let tx = store.write().await.unwrap();
    tx.connection().execute(sql, ()).await.unwrap();
    tx.commit().await.unwrap();
    let tx = store.read().await.unwrap();
    let sql = "SELECT count(*) FROM app_note";
    let mut rows = tx.connection().query(sql, ()).await.unwrap();
    let notes = rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap();
    assert_eq!(notes, 1);
}

#[tokio::test]
async fn a_read_that_fails_to_begin_leaves_the_held_write_as_it_was() {
    let mut store = SqliteStore::new().await.unwrap();
    let mut tx = store.write().await.unwrap();
    assert!(store.read().await.is_err());
    tx.insert(statement("urn:new")).await.unwrap();
    tx.commit().await.unwrap();
}
