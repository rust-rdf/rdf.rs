// This is free and unencumbered software released into the public domain.

#![cfg(all(feature = "std", feature = "revisions"))]

use futures::TryStreamExt;
use rdf_model::{HeapQuad, HeapQuadPattern, HeapTerm};
use rdf_store_sqlite::{
    NodeColumn, ReadTransaction, SqliteError, SqliteStore, Store, WriteTransaction,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A new database, and a connection of its own to it, to look at its rows.
async fn database() -> (tempfile::TempDir, libsql::Database, libsql::Connection) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let db = libsql::Builder::new_local(path.to_str().unwrap())
        .build()
        .await
        .unwrap();
    let conn = db.connect().unwrap();
    (directory, db, conn)
}

/// A statement whose object is a string.
fn statement(o: &str) -> HeapQuad {
    let iri = |value: &str| HeapTerm::iri(value);
    HeapQuad::new(iri("urn:s"), iri("urn:p"), HeapTerm::string(o), None)
}

async fn insert(store: &mut SqliteStore, statement: &HeapQuad) {
    let mut tx = store.write().await.unwrap();
    tx.insert(statement.clone()).await.unwrap();
    tx.commit().await.unwrap();
}

async fn remove(store: &mut SqliteStore, statement: &HeapQuad) {
    let mut tx = store.write().await.unwrap();
    tx.remove(statement.clone()).await.unwrap();
    tx.commit().await.unwrap();
}

/// The statements that hold, in order.
async fn holding(store: &mut SqliteStore) -> Vec<HeapQuad> {
    let tx = store.read().await.unwrap();
    let mut found: Vec<_> = tx
        .r#match(HeapQuadPattern::default())
        .try_collect()
        .await
        .unwrap();
    found.sort();
    found
}

/// The revisions that added and removed each row of a statement table, in
/// the order of the revisions that added them.
async fn rows(conn: &libsql::Connection, table: &str) -> Vec<(i64, Option<i64>)> {
    let sql = format!("SELECT r_from, r_to FROM {table} ORDER BY r_from");
    let mut rows = conn.query(&sql, ()).await.unwrap();
    let mut found = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        found.push((row.get(0).unwrap(), row.get(1).unwrap()));
    }
    found
}

/// The ids and times of the store's revisions, in order.
async fn revisions(conn: &libsql::Connection) -> Vec<(i64, i64)> {
    let sql = "SELECT id, time FROM rdf_revision ORDER BY id";
    let mut rows = conn.query(sql, ()).await.unwrap();
    let mut found = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        found.push((row.get(0).unwrap(), row.get(1).unwrap()));
    }
    found
}

/// The origins of the store's revisions, in order, by their nodes' values.
async fn origins(conn: &libsql::Connection) -> Vec<Option<String>> {
    let sql = "SELECT n.val FROM rdf_revision r
                 LEFT JOIN rdf_node n ON n.id = r.origin ORDER BY r.id";
    let mut rows = conn.query(sql, ()).await.unwrap();
    let mut found = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        found.push(row.get(0).unwrap());
    }
    found
}

/// Whether the store has interned a node of a value.
async fn interned(conn: &libsql::Connection, val: &str) -> bool {
    let sql = "SELECT 1 FROM rdf_node WHERE val = ?1";
    let mut rows = conn.query(sql, [val]).await.unwrap();
    rows.next().await.unwrap().is_some()
}

/// The graphs of the rows of named graphs' statements whose objects are
/// strings, in order, by their nodes' values.
async fn graphs(conn: &libsql::Connection) -> Vec<String> {
    let sql = "SELECT n.val FROM rdf_quad_str t
                 JOIN rdf_node n ON n.id = t.g ORDER BY n.val";
    let mut rows = conn.query(sql, ()).await.unwrap();
    let mut found = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        found.push(row.get(0).unwrap());
    }
    found
}

/// Expunges, in a transaction of its own, and gives the revision that did.
async fn expunge(
    store: &mut SqliteStore,
    graph: Option<&HeapTerm>,
    upto: i64,
    roots: &[NodeColumn<'_>],
) -> i64 {
    let mut tx = store.write().await.unwrap();
    let revision = tx.expunge(graph, upto, roots).await.unwrap();
    tx.commit().await.unwrap();
    revision
}

/// The milliseconds since the store's epoch, 2026-01-01.
fn millis_now() -> i64 {
    let epoch = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    let since = SystemTime::now().duration_since(epoch).unwrap();
    since.as_millis() as i64
}

#[tokio::test]
async fn removing_a_statement_closes_its_row_and_adding_it_again_opens_one() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let a = statement("a");

    insert(&mut store, &a).await;
    remove(&mut store, &a).await;
    assert!(holding(&mut store).await.is_empty());
    assert_eq!(rows(&conn, "rdf_triple_str").await, [(1, Some(2))]);

    insert(&mut store, &a).await;
    assert_eq!(holding(&mut store).await, [a]);
    assert_eq!(
        rows(&conn, "rdf_triple_str").await,
        [(1, Some(2)), (3, None)]
    );
    let ids: Vec<_> = revisions(&conn).await.iter().map(|r| r.0).collect();
    assert_eq!(ids, [1, 2, 3]);
}

#[tokio::test]
async fn revisions_are_stamped_in_order_by_the_store_clock() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let before = millis_now();
    insert(&mut store, &statement("a")).await;
    insert(&mut store, &statement("b")).await;
    remove(&mut store, &statement("a")).await;
    let after = millis_now();

    let times: Vec<_> = revisions(&conn).await.iter().map(|r| r.1).collect();
    assert_eq!(times.len(), 3);
    assert!(times.windows(2).all(|pair| pair[0] < pair[1]));
    // The milliseconds since the epoch in the high bits, a counter in the
    // low 16.
    assert!(
        times
            .iter()
            .all(|time| (before..=after).contains(&(time >> 16)))
    );
}

#[tokio::test]
async fn the_clock_resumes_ahead_of_the_latest_revision() {
    let (directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    insert(&mut store, &statement("a")).await;
    drop(store);
    // A revision stamped a day ahead, as one from a device whose clock
    // runs ahead might be.
    let ahead = ((millis_now() + 86_400_000) << 16) | 7;
    conn.execute("INSERT INTO rdf_revision (time) VALUES (?1)", [ahead])
        .await
        .unwrap();

    let path = directory.path().join("store.db");
    let mut store = SqliteStore::open(path.to_str().unwrap()).await.unwrap();
    insert(&mut store, &statement("b")).await;
    let latest = revisions(&conn).await.last().unwrap().1;
    assert_eq!(latest, ahead + 1);
}

#[tokio::test]
async fn a_transaction_that_changes_nothing_makes_no_revision() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let a = statement("a");

    // Clearing an empty store.
    let mut tx = store.write().await.unwrap();
    tx.clear().await.unwrap();
    tx.commit().await.unwrap();
    assert!(revisions(&conn).await.is_empty());

    // Adding what holds, and removing what does not.
    insert(&mut store, &a).await;
    let mut tx = store.write().await.unwrap();
    tx.insert(a.clone()).await.unwrap();
    tx.remove(statement("b")).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(revisions(&conn).await.len(), 1);
    assert_eq!(rows(&conn, "rdf_triple_str").await, [(1, None)]);
}

#[tokio::test]
async fn a_change_undone_within_its_transaction_leaves_no_trace() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let (a, b) = (statement("a"), statement("b"));

    // Added and removed again.
    let mut tx = store.write().await.unwrap();
    tx.insert(a.clone()).await.unwrap();
    tx.remove(a.clone()).await.unwrap();
    tx.commit().await.unwrap();
    assert!(revisions(&conn).await.is_empty());
    assert!(rows(&conn, "rdf_triple_str").await.is_empty());

    // Removed and added again, and cleared and added again.
    insert(&mut store, &b).await;
    let held = rows(&conn, "rdf_triple_str").await;
    let mut tx = store.write().await.unwrap();
    tx.remove(b.clone()).await.unwrap();
    tx.insert(b.clone()).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.clear().await.unwrap();
    tx.insert(b.clone()).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(revisions(&conn).await.len(), 1);
    assert_eq!(rows(&conn, "rdf_triple_str").await, held);
    assert_eq!(holding(&mut store).await, [b]);
}

#[tokio::test]
async fn clearing_closes_every_row() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let mut tx = store.write().await.unwrap();
    // A row in every statement table.
    for graph in [None, Some(HeapTerm::iri("urn:g"))] {
        for o in [
            HeapTerm::iri("urn:o"),
            HeapTerm::string("o"),
            HeapTerm::typed_literal("1", xsd::INTEGER),
        ] {
            let statement = HeapQuad::new(HeapTerm::iri("urn:s"), HeapTerm::iri("urn:p"), o, None);
            let statement = match &graph {
                Some(graph) => statement.with_context(graph.clone()),
                None => statement,
            };
            tx.insert(statement).await.unwrap();
        }
    }
    tx.commit().await.unwrap();

    let mut tx = store.write().await.unwrap();
    tx.clear().await.unwrap();
    tx.commit().await.unwrap();
    assert!(holding(&mut store).await.is_empty());
    for table in [
        "rdf_triple",
        "rdf_triple_str",
        "rdf_triple_num",
        "rdf_quad",
        "rdf_quad_str",
        "rdf_quad_num",
    ] {
        assert_eq!(rows(&conn, table).await, [(1, Some(2))], "{table}");
    }
}

#[tokio::test]
async fn a_statement_held_by_more_than_one_row_is_read_once_and_removed_whole() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let a = statement("a");
    insert(&mut store, &a).await;
    // A second open row of the statement, from another origin's revision,
    // as replicating it might add.
    for sql in [
        "INSERT INTO rdf_node (kind, val) VALUES (0, 'urn:origin')",
        "INSERT INTO rdf_revision (time, origin)
           SELECT 1, id FROM rdf_node WHERE val = 'urn:origin'",
        "INSERT INTO rdf_triple_str (s, p, o_dt, o_lang, o_dir, o_val, r_from)
           SELECT s, p, o_dt, o_lang, o_dir, o_val, 2 FROM rdf_triple_str",
    ] {
        conn.execute(sql, ()).await.unwrap();
    }

    assert_eq!(holding(&mut store).await, std::slice::from_ref(&a));
    let tx = store.read().await.unwrap();
    assert_eq!(tx.count(HeapQuadPattern::default()).await.unwrap(), 1);
    drop(tx);

    remove(&mut store, &a).await;
    assert!(holding(&mut store).await.is_empty());
    assert_eq!(
        rows(&conn, "rdf_triple_str").await,
        [(1, Some(3)), (2, Some(3))]
    );
}

#[tokio::test]
async fn a_revision_has_the_origin_that_its_transaction_names() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();

    // Named before the transaction's first change, after it, or not at all.
    let mut tx = store.write().await.unwrap();
    tx.set_origin(HeapTerm::iri("urn:origin")).await.unwrap();
    tx.insert(statement("a")).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.insert(statement("b")).await.unwrap();
    tx.set_origin(HeapTerm::bnode("origin")).await.unwrap();
    tx.commit().await.unwrap();
    insert(&mut store, &statement("c")).await;

    let origins = origins(&conn).await;
    let expected = [Some("urn:origin"), Some("origin"), None];
    assert_eq!(origins, expected.map(|origin| origin.map(String::from)));
}

#[tokio::test]
async fn a_transaction_that_changes_nothing_interns_no_origin() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.set_origin(HeapTerm::iri("urn:origin")).await.unwrap();
    tx.remove(statement("a")).await.unwrap();
    tx.commit().await.unwrap();
    assert!(revisions(&conn).await.is_empty());
    assert!(!interned(&conn, "urn:origin").await);
}

#[tokio::test]
async fn only_a_node_can_be_an_origin() {
    let (_directory, db, _conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let mut tx = store.write().await.unwrap();
    let literal = tx.set_origin(HeapTerm::string("origin")).await;
    assert!(matches!(literal, Err(SqliteError::InvalidLiteralTerm)));
    let marker = tx.set_origin(HeapTerm::DefaultGraph).await;
    assert!(matches!(marker, Err(SqliteError::InvalidDefaultGraphTerm)));
}

#[tokio::test]
async fn expunging_erases_the_rows_removed_up_to_a_time() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let (a, b, c) = (statement("a"), statement("b"), statement("c"));
    insert(&mut store, &a).await;
    remove(&mut store, &a).await;
    insert(&mut store, &b).await;
    remove(&mut store, &b).await;
    insert(&mut store, &c).await;

    // Up to the time of the revision that removed `a`.
    let upto = revisions(&conn).await[1].1;
    assert_eq!(expunge(&mut store, None, upto, &[]).await, 6);
    assert_eq!(
        rows(&conn, "rdf_triple_str").await,
        [(3, Some(4)), (5, None)]
    );

    // Up to the end of time, which leaves what holds.
    expunge(&mut store, None, i64::MAX, &[]).await;
    assert_eq!(rows(&conn, "rdf_triple_str").await, [(5, None)]);
    assert_eq!(holding(&mut store).await, [c]);
}

#[tokio::test]
async fn expunging_a_graph_leaves_the_others() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let a = statement("a");
    let statements = [
        a.clone(),
        a.clone().with_context(HeapTerm::iri("urn:g")),
        a.clone().with_context(HeapTerm::iri("urn:h")),
    ];
    let mut tx = store.write().await.unwrap();
    for statement in &statements {
        tx.insert(statement.clone()).await.unwrap();
    }
    tx.commit().await.unwrap();
    let mut tx = store.write().await.unwrap();
    for statement in &statements {
        tx.remove(statement.clone()).await.unwrap();
    }
    tx.commit().await.unwrap();

    // A graph that the store has never held has nothing to expunge.
    expunge(&mut store, Some(&HeapTerm::iri("urn:none")), i64::MAX, &[]).await;
    assert_eq!(graphs(&conn).await, ["urn:g", "urn:h"]);
    assert_eq!(rows(&conn, "rdf_triple_str").await.len(), 1);

    expunge(&mut store, Some(&HeapTerm::iri("urn:g")), i64::MAX, &[]).await;
    assert_eq!(graphs(&conn).await, ["urn:h"]);
    assert_eq!(rows(&conn, "rdf_triple_str").await.len(), 1);

    expunge(&mut store, Some(&HeapTerm::DefaultGraph), i64::MAX, &[]).await;
    assert_eq!(graphs(&conn).await, ["urn:h"]);
    assert!(rows(&conn, "rdf_triple_str").await.is_empty());
}

#[tokio::test]
async fn expunging_erases_the_nodes_that_nothing_refers_to_any_longer() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let iri = |value: &str| HeapTerm::iri(value);
    let gone = HeapQuad::new(iri("urn:s"), iri("urn:gone"), iri("urn:o"), None);
    let mut tx = store.write().await.unwrap();
    tx.set_origin(iri("urn:origin")).await.unwrap();
    tx.insert(gone.clone()).await.unwrap();
    tx.insert(statement("a")).await.unwrap();
    tx.commit().await.unwrap();
    remove(&mut store, &gone).await;

    expunge(&mut store, None, i64::MAX, &[]).await;
    assert!(!interned(&conn, "urn:gone").await);
    assert!(!interned(&conn, "urn:o").await);
    // A statement that holds still refers to these, and a revision to its
    // origin.
    for val in ["urn:s", "urn:p", "urn:origin"] {
        assert!(interned(&conn, val).await, "{val}");
    }
}

#[tokio::test]
async fn expunging_keeps_the_nodes_that_an_application_holds() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let iri = |value: &str| HeapTerm::iri(value);
    let statements =
        ["urn:held", "urn:gone"].map(|o| HeapQuad::new(iri("urn:s"), iri("urn:p"), iri(o), None));
    let mut tx = store.write().await.unwrap();
    for statement in &statements {
        tx.insert(statement.clone()).await.unwrap();
    }
    // The application's own table refers to one of the nodes, and has a
    // row that refers to none.
    for sql in [
        "CREATE TABLE app_device (node integer REFERENCES rdf_node(id))",
        "INSERT INTO app_device (node)
           SELECT id FROM rdf_node WHERE val = 'urn:held'",
        "INSERT INTO app_device (node) VALUES (NULL)",
    ] {
        tx.connection().execute(sql, ()).await.unwrap();
    }
    tx.commit().await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.clear().await.unwrap();
    tx.commit().await.unwrap();

    let roots = [NodeColumn::new("app_device", "node")];
    expunge(&mut store, None, i64::MAX, &roots).await;
    assert!(interned(&conn, "urn:held").await);
    assert!(!interned(&conn, "urn:gone").await);
}

#[tokio::test]
async fn interning_a_node_makes_no_revision() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.intern(&HeapTerm::iri("urn:node")).await.unwrap();
    tx.commit().await.unwrap();
    assert!(revisions(&conn).await.is_empty());
    assert!(interned(&conn, "urn:node").await);
}

#[tokio::test]
async fn an_erased_node_leaves_its_id_to_no_other() {
    let (_directory, db, _conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let iri = |value: &str| HeapTerm::iri(value);
    let node = iri("urn:gone");
    let gone = HeapQuad::new(iri("urn:s"), iri("urn:p"), node.clone(), None);
    insert(&mut store, &gone).await;
    remove(&mut store, &gone).await;

    let mut tx = store.write().await.unwrap();
    let before = tx.intern(&node).await.unwrap();
    // Every node goes, which leaves `rdf_node` empty.
    tx.expunge(None, i64::MAX, &[]).await.unwrap();
    let after = tx.intern(&node).await.unwrap();
    tx.commit().await.unwrap();
    assert!(after > before);
}

#[tokio::test]
async fn an_expunge_is_a_revision_even_if_it_erases_nothing() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.set_origin(HeapTerm::iri("urn:origin")).await.unwrap();
    assert_eq!(tx.expunge(None, i64::MAX, &[]).await.unwrap(), 1);
    tx.commit().await.unwrap();
    assert_eq!(origins(&conn).await, [Some("urn:origin".into())]);
}

#[tokio::test]
async fn an_expunge_erases_what_its_own_revision_removed() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let a = statement("a");
    insert(&mut store, &a).await;

    let mut tx = store.write().await.unwrap();
    tx.remove(a.clone()).await.unwrap();
    assert_eq!(tx.expunge(None, i64::MAX, &[]).await.unwrap(), 2);
    tx.commit().await.unwrap();
    assert!(rows(&conn, "rdf_triple_str").await.is_empty());
    assert_eq!(revisions(&conn).await.len(), 2);
}

#[tokio::test]
async fn only_a_graph_can_be_expunged() {
    let (_directory, db, _conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let mut tx = store.write().await.unwrap();
    let literal = tx.expunge(Some(&HeapTerm::string("g")), 0, &[]).await;
    assert!(matches!(literal, Err(SqliteError::InvalidLiteralTerm)));
}

#[tokio::test]
async fn a_transaction_begun_to_read_names_no_origin_and_expunges_nothing() {
    let (_directory, db, conn) = database().await;
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let a = statement("a");
    insert(&mut store, &a).await;
    remove(&mut store, &a).await;

    let mut tx = store.read().await.unwrap();
    let origin = tx.set_origin(HeapTerm::iri("urn:origin")).await;
    assert!(matches!(origin, Err(SqliteError::ReadOnly)));
    let expunged = tx.expunge(None, i64::MAX, &[]).await;
    assert!(matches!(expunged, Err(SqliteError::ReadOnly)));
    tx.commit().await.unwrap();
    assert_eq!(rows(&conn, "rdf_triple_str").await, [(1, Some(2))]);
    assert_eq!(revisions(&conn).await.len(), 2);
}

#[tokio::test]
async fn rows_are_indexed_by_statement_while_open_and_by_revision_once_closed() {
    let (_directory, db, conn) = database().await;
    let _store = SqliteStore::with_database(db).await.unwrap();
    let sql = "SELECT name FROM sqlite_schema
                 WHERE type = 'index' AND name LIKE 'rdf%' ORDER BY name";
    let mut rows = conn.query(sql, ()).await.unwrap();
    let mut found: Vec<String> = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        found.push(row.get(0).unwrap());
    }
    let mut expected = Vec::new();
    for table in [
        "rdf_triple",
        "rdf_triple_str",
        "rdf_triple_num",
        "rdf_quad",
        "rdf_quad_str",
        "rdf_quad_num",
    ] {
        expected.push(format!("{table}_closed"));
        expected.push(format!("{table}_open"));
    }
    expected.sort();
    assert_eq!(found, expected);
}

#[tokio::test]
async fn a_store_that_keeps_no_revisions_is_refused() {
    let (_directory, db, conn) = database().await;
    // As a build without the feature makes it.
    conn.execute_batch(include_str!("../etc/schema.sql"))
        .await
        .unwrap();
    let opened = SqliteStore::with_database(db).await;
    assert!(matches!(opened, Err(SqliteError::StoreWithoutRevisions)));
}
