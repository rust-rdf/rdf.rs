// This is free and unencumbered software released into the public domain.

#![cfg(feature = "std")]

use futures::TryStreamExt;
use rdf_model::{HeapQuad, HeapQuadPattern, HeapTerm};
use rdf_store_sqlite::{
    ReadTransaction, SqliteError, SqliteStore, SqliteTransaction, Store, WriteTransaction,
};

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

/// How many nodes the store has interned.
async fn nodes(tx: &SqliteTransaction) -> i64 {
    let sql = "SELECT count(*) FROM rdf_node";
    let mut rows = tx.connection().query(sql, ()).await.unwrap();
    rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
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

#[tokio::test]
async fn an_application_refers_to_a_node_by_the_id_it_is_interned_by() {
    let mut store = SqliteStore::new().await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.insert(statement()).await.unwrap();

    // A node that the store holds already, and one that it interns now,
    // once only.
    let s = tx.intern(&HeapTerm::iri("urn:s")).await.unwrap();
    let b = tx.intern(&HeapTerm::bnode("b")).await.unwrap();
    assert_ne!(s, b);
    assert_eq!(tx.intern(&HeapTerm::bnode("b")).await.unwrap(), b);
    let sql = "SELECT val FROM rdf_node WHERE id = ?1";
    for (id, val) in [(s, "urn:s"), (b, "b")] {
        let mut rows = tx.connection().query(sql, [id as i64]).await.unwrap();
        let row = rows.next().await.unwrap().unwrap();
        assert_eq!(row.get::<String>(0).unwrap(), val);
    }

    let literal = tx.intern(&HeapTerm::string("s")).await;
    assert!(matches!(literal, Err(SqliteError::InvalidLiteralTerm)));
    let marker = tx.intern(&HeapTerm::DefaultGraph).await;
    assert!(matches!(marker, Err(SqliteError::InvalidDefaultGraphTerm)));
}

#[tokio::test]
async fn looking_a_node_up_changes_nothing() {
    let mut store = SqliteStore::new().await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.insert(statement()).await.unwrap();
    let s = tx.intern(&HeapTerm::iri("urn:s")).await.unwrap();
    assert_eq!(tx.lookup(&HeapTerm::iri("urn:s")).await.unwrap(), Some(s));

    // Not even in a transaction begun to write.
    let interned = nodes(&tx).await;
    let none = tx.lookup(&HeapTerm::bnode("none")).await.unwrap();
    assert_eq!(none, None);
    assert_eq!(nodes(&tx).await, interned);

    let literal = tx.lookup(&HeapTerm::string("s")).await;
    assert!(matches!(literal, Err(SqliteError::InvalidLiteralTerm)));
    let marker = tx.lookup(&HeapTerm::DefaultGraph).await;
    assert!(matches!(marker, Err(SqliteError::InvalidDefaultGraphTerm)));
}

#[tokio::test]
async fn a_transaction_begun_to_read_interns_no_new_node() {
    let mut store = SqliteStore::new().await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.insert(statement()).await.unwrap();
    let s = tx.intern(&HeapTerm::iri("urn:s")).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = store.read().await.unwrap();
    let interned = nodes(&tx).await;
    assert_eq!(tx.intern(&HeapTerm::iri("urn:s")).await.unwrap(), s);
    let new = tx.intern(&HeapTerm::iri("urn:new")).await;
    assert!(matches!(new, Err(SqliteError::ReadOnly)));
    assert_eq!(nodes(&tx).await, interned);
}
