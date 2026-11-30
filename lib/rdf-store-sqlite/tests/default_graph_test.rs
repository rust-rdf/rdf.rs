// This is free and unencumbered software released into the public domain.

#![cfg(feature = "std")]

use futures::TryStreamExt;
use rdf_model::{DEFAULT_GRAPH, DEFAULT_GRAPH_URN, HeapQuad, HeapQuadPattern, HeapTerm};
use rdf_store_sqlite::{ReadTransaction, SqliteError, SqliteStore, Store, WriteTransaction};

#[tokio::test]
async fn named_graphs_are_kept_apart_from_the_default_graph_and_each_other() {
    let mut store = SqliteStore::new().await.unwrap();
    let mut tx = store.write().await.unwrap();
    let triple = |o: &HeapTerm| {
        HeapQuad::new(
            HeapTerm::iri("urn:s"),
            HeapTerm::iri("urn:p"),
            o.clone(),
            None,
        )
    };
    let all = HeapQuadPattern::default;
    let objects = [
        HeapTerm::iri("urn:o"),
        HeapTerm::string("o"),
        HeapTerm::tagged_string_with_dir("o", "ar", rdf_model::BaseDirection::Rtl),
        HeapTerm::typed_literal("1", xsd::INTEGER),
    ];
    let graphs = [
        HeapTerm::iri("urn:g"),
        HeapTerm::bnode("g"),
        // The default graph's IRI names a graph like any other.
        HeapTerm::iri(DEFAULT_GRAPH_URN),
    ];
    for object in &objects {
        // The default-graph marker stands for the default graph.
        tx.insert(triple(object)).await.unwrap();
        tx.insert(HeapQuad::new(
            HeapTerm::iri("urn:s"),
            HeapTerm::iri("urn:p"),
            object.clone(),
            Some(DEFAULT_GRAPH.into()),
        ))
        .await
        .unwrap();
        for graph in &graphs {
            tx.insert(triple(object).with_context(graph.clone()))
                .await
                .unwrap();
        }
    }
    assert_eq!(tx.count(all()).await.unwrap(), 16);
    let in_default = HeapQuadPattern::with_default_context();
    assert_eq!(tx.count(in_default.clone()).await.unwrap(), 4);
    for graph in &graphs {
        let mut found = tx
            .r#match(HeapQuadPattern::with_context(graph.clone()))
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        found.sort();
        let mut expected: Vec<_> = objects
            .iter()
            .map(|object| triple(object).with_context(graph.clone()))
            .collect();
        expected.sort();
        assert_eq!(found, expected);
    }
    let mut contexts = tx.contexts().try_collect::<Vec<_>>().await.unwrap();
    contexts.sort();
    let mut names = graphs.to_vec();
    names.sort();
    assert_eq!(contexts, names);

    // Removing a statement from one graph leaves the same triple in the others.
    let named = triple(&objects[1]).with_context(graphs[0].clone());
    tx.remove(named.clone()).await.unwrap();
    assert!(!tx.contains(named.to_quad_pattern()).await.unwrap());
    assert!(
        tx.contains(triple(&objects[1]).to_quad_pattern())
            .await
            .unwrap()
    );
    assert_eq!(tx.count(all()).await.unwrap(), 15);
    // Deleting a graph's statements takes those alone.
    tx.delete(HeapQuadPattern::with_context(graphs[1].clone()))
        .await
        .unwrap();
    assert_eq!(tx.count(all()).await.unwrap(), 11);
    assert_eq!(tx.count(in_default).await.unwrap(), 4);

    // A literal names no graph.
    let in_literal = triple(&objects[0]).with_context(HeapTerm::string("g"));
    assert!(matches!(
        tx.insert(in_literal).await,
        Err(SqliteError::InvalidLiteralTerm)
    ));
    tx.clear().await.unwrap();
    assert!(tx.is_empty().await.unwrap());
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
        HeapTerm::tagged_string("a", "en"),
        // RDF 1.2's base direction, which tells these apart.
        HeapTerm::tagged_string_with_dir("a", "en", rdf_model::BaseDirection::Ltr),
        HeapTerm::tagged_string_with_dir("a", "en", rdf_model::BaseDirection::Rtl),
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

    // A typed literal of `xsd:string` is the same RDF term as the plain
    // string, so it is held, found, and given back as that.
    let same = quad(HeapTerm::typed_literal("a", xsd::STRING));
    tx.insert(same.clone()).await.unwrap();
    assert_eq!(tx.count(HeapQuadPattern::default()).await.unwrap(), 8);
    assert_eq!(
        tx.r#match(same.to_quad_pattern())
            .try_collect::<Vec<_>>()
            .await
            .unwrap(),
        vec![quad(HeapTerm::string("a"))]
    );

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

#[tokio::test]
async fn removing_deleting_and_clearing_take_statements_away() {
    let mut store = SqliteStore::new().await.unwrap();
    let all = HeapQuadPattern::default;
    let quad = |s: &str, o| HeapQuad::new(HeapTerm::iri(s), HeapTerm::iri("urn:p"), o, None);
    let of_a = [
        quad("urn:a", HeapTerm::iri("urn:o")),
        quad("urn:a", HeapTerm::string("x")),
        quad("urn:a", HeapTerm::tagged_string("x", "en")),
        quad("urn:a", HeapTerm::typed_literal("01", xsd::INTEGER)),
    ];
    let of_b = quad("urn:b", HeapTerm::iri("urn:o"));

    let mut tx = store.write().await.unwrap();
    for statement in of_a.iter().chain([&of_b]) {
        tx.insert(statement.clone()).await.unwrap();
    }
    // Removing a statement leaves the others, even those that share its terms.
    tx.remove(of_a[1].clone()).await.unwrap();
    assert!(!tx.contains(of_a[1].to_quad_pattern()).await.unwrap());
    assert_eq!(tx.count(all()).await.unwrap(), 4);
    // Removing what is not there is no error, whatever its terms.
    tx.remove(of_a[1].clone()).await.unwrap();
    tx.remove(quad("urn:never", HeapTerm::string("seen")))
        .await
        .unwrap();
    assert_eq!(tx.count(all()).await.unwrap(), 4);

    // Deleting by a pattern takes every statement that matches it, and no
    // other.
    tx.delete(HeapQuadPattern::with_subject(HeapTerm::iri("urn:a")))
        .await
        .unwrap();
    let left = tx.r#match(all()).try_collect::<Vec<_>>().await.unwrap();
    assert_eq!(left, vec![of_b.clone()]);
    tx.commit().await.unwrap();

    // A transaction that is rolled back changes nothing.
    let mut tx = store.write().await.unwrap();
    tx.remove(of_b.clone()).await.unwrap();
    tx.rollback().await.unwrap();

    // What was committed lasts, and clearing takes all of it.
    let mut tx = store.write().await.unwrap();
    assert_eq!(tx.count(all()).await.unwrap(), 1);
    tx.clear().await.unwrap();
    assert!(tx.is_empty().await.unwrap());
    tx.commit().await.unwrap();
    assert!(store.read().await.unwrap().is_empty().await.unwrap());
}

#[tokio::test]
async fn keeps_its_statements_beside_other_data_in_an_open_database() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shared.db");
    let path = path.to_str().unwrap();
    // An application's own database, with data of its own.
    let db = libsql::Builder::new_local(path).build().await.unwrap();
    let conn = db.connect().unwrap();
    conn.execute("CREATE TABLE app (note TEXT)", ())
        .await
        .unwrap();
    conn.execute("INSERT INTO app (note) VALUES ('kept')", ())
        .await
        .unwrap();

    let statement = HeapQuad::new(
        HeapTerm::iri("urn:s"),
        HeapTerm::iri("urn:p"),
        HeapTerm::string("o"),
        None,
    );
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let mut tx = store.write().await.unwrap();
    tx.insert(statement.clone()).await.unwrap();
    tx.commit().await.unwrap();
    drop(store);

    // The application's data is as it was.
    let mut rows = conn.query("SELECT note FROM app", ()).await.unwrap();
    let row = rows.next().await.unwrap().unwrap();
    assert_eq!(row.get::<String>(0).unwrap(), "kept");
    drop((rows, conn));

    // And the store's statements are there for a later opening.
    let mut store = SqliteStore::open(path).await.unwrap();
    let tx = store.read().await.unwrap();
    assert!(tx.contains(statement.to_quad_pattern()).await.unwrap());
}

#[tokio::test]
async fn a_transaction_that_is_dropped_unfinished_leaves_nothing_behind() {
    let mut store = SqliteStore::new().await.unwrap();
    let quad = |o| HeapQuad::new(HeapTerm::iri("urn:s"), HeapTerm::iri("urn:p"), o, None);
    let (dropped, kept) = (
        quad(HeapTerm::string("dropped")),
        quad(HeapTerm::string("kept")),
    );

    // Dropped with a change made, as when the caller stops waiting for it.
    let mut tx = store.write().await.unwrap();
    tx.insert(dropped.clone()).await.unwrap();
    drop(tx);
    // Dropped after reading, as a read transaction usually is.
    let tx = store.read().await.unwrap();
    assert!(!tx.contains(dropped.to_quad_pattern()).await.unwrap());
    drop(tx);

    // Neither keeps a later transaction from beginning, nor leaves a trace.
    let mut tx = store.write().await.unwrap();
    assert!(!tx.contains(dropped.to_quad_pattern()).await.unwrap());
    tx.insert(kept.clone()).await.unwrap();
    tx.commit().await.unwrap();
    let tx = store.read().await.unwrap();
    let found = tx
        .r#match(HeapQuadPattern::default())
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(found, vec![kept]);
}

#[tokio::test]
async fn one_transaction_is_held_at_a_time() {
    let mut store = SqliteStore::new().await.unwrap();
    let first = store.write().await.unwrap();
    // The store has one connection, so a second one cannot begin...
    assert!(store.write().await.is_err());
    assert!(store.read().await.is_err());
    // ...until the first is finished, or dropped.
    first.rollback().await.unwrap();
    let second = store.read().await.unwrap();
    drop(second);
    assert!(store.write().await.is_ok());
}

#[tokio::test]
async fn making_its_tables_drops_nothing_that_is_there() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shared.db");
    let path = path.to_str().unwrap();
    // One of the store's tables, already there with a row in it, as after
    // an opening that was cut short before the store's tables were all made.
    let db = libsql::Builder::new_local(path).build().await.unwrap();
    let conn = db.connect().unwrap();
    conn.execute(
        "CREATE TABLE rdf_node (id integer PRIMARY KEY, kind integer, val text)",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO rdf_node (kind, val) VALUES (0, 'urn:kept')",
        (),
    )
    .await
    .unwrap();

    SqliteStore::with_database(db).await.unwrap();
    let mut rows = conn
        .query("SELECT val FROM rdf_node WHERE kind = 0", ())
        .await
        .unwrap();
    let row = rows.next().await.unwrap().unwrap();
    assert_eq!(row.get::<String>(0).unwrap(), "urn:kept");
}

#[cfg(not(feature = "revisions"))]
#[tokio::test]
async fn a_store_that_keeps_revisions_is_refused_without_the_feature() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let path = path.to_str().unwrap();
    let db = libsql::Builder::new_local(path).build().await.unwrap();
    let conn = db.connect().unwrap();
    // As a build with the feature makes it.
    conn.execute_batch(include_str!("../etc/revisions.sql"))
        .await
        .unwrap();
    let opened = SqliteStore::with_database(db).await;
    assert!(matches!(opened, Err(SqliteError::StoreWithRevisions)));
}

#[tokio::test]
async fn every_literal_refers_to_its_datatype() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let path = path.to_str().unwrap();
    let db = libsql::Builder::new_local(path).build().await.unwrap();
    let conn = db.connect().unwrap();
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let mut tx = store.write().await.unwrap();
    for literal in [
        HeapTerm::string("a"),
        HeapTerm::tagged_string("a", "en"),
        HeapTerm::typed_literal("1", xsd::INTEGER),
    ] {
        let quad = HeapQuad::new(
            HeapTerm::iri("urn:s"),
            HeapTerm::iri("urn:p"),
            literal,
            None,
        );
        tx.insert(quad).await.unwrap();
    }
    tx.commit().await.unwrap();

    let mut rows = conn
        .query(
            r#"
            SELECT d.val
              FROM (SELECT o_dt FROM rdf_triple_str UNION ALL SELECT o_dt FROM rdf_triple_num) t
              JOIN rdf_node d ON t.o_dt = d.id
              ORDER BY d.val
            "#,
            (),
        )
        .await
        .unwrap();
    let mut datatypes = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        datatypes.push(row.get::<String>(0).unwrap());
    }
    assert_eq!(
        datatypes,
        [
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString",
            "http://www.w3.org/2001/XMLSchema#integer",
            "http://www.w3.org/2001/XMLSchema#string",
        ]
    );
}

#[tokio::test]
async fn a_triple_term_is_reported_as_one_that_cannot_be_read_yet() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let path = path.to_str().unwrap();
    let db = libsql::Builder::new_local(path).build().await.unwrap();
    let conn = db.connect().unwrap();
    let mut store = SqliteStore::with_database(db).await.unwrap();
    // A statement whose object is a node of the kind set aside for RDF
    // 1.2's triple terms, written as a later version might write it.
    let mut tx = store.write().await.unwrap();
    let iri = |value: &str| HeapTerm::iri(value);
    tx.insert(HeapQuad::new(
        iri("urn:s"),
        iri("urn:p"),
        iri("urn:o"),
        None,
    ))
    .await
    .unwrap();
    tx.commit().await.unwrap();
    conn.execute("UPDATE rdf_node SET kind = 2 WHERE val = 'urn:o'", ())
        .await
        .unwrap();

    let tx = store.read().await.unwrap();
    let found = tx
        .r#match(HeapQuadPattern::default())
        .try_collect::<Vec<_>>()
        .await;
    assert!(matches!(found, Err(SqliteError::UnsupportedTripleTerm)));
}

#[tokio::test]
async fn numbers_spelled_canonically_are_held_as_numbers() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let path = path.to_str().unwrap();
    let db = libsql::Builder::new_local(path).build().await.unwrap();
    let conn = db.connect().unwrap();
    let mut store = SqliteStore::with_database(db).await.unwrap();
    let quad = |o: HeapTerm| HeapQuad::new(HeapTerm::iri("urn:s"), HeapTerm::iri("urn:p"), o, None);
    let canonical = [
        ("42", xsd::INTEGER),
        ("0", xsd::INTEGER),
        ("-7", xsd::INT),
        ("42", xsd::DECIMAL),
        ("1.5E0", xsd::DOUBLE),
        ("1.0E2", xsd::DOUBLE),
        ("1.0E-1", xsd::DOUBLE),
        ("0.0E0", xsd::DOUBLE),
        ("1.5E0", xsd::FLOAT),
    ];
    let spelled_otherwise = [
        ("042", xsd::INTEGER),
        ("+5", xsd::INTEGER),
        ("-0", xsd::INTEGER),
        ("99999999999999999999", xsd::INTEGER),
        ("300", xsd::BYTE),
        ("42.0", xsd::DECIMAL),
        ("1.5", xsd::DECIMAL),
        ("100", xsd::DOUBLE),
        ("1E0", xsd::DOUBLE),
        ("-0.0E0", xsd::DOUBLE),
        ("INF", xsd::DOUBLE),
        ("NaN", xsd::DOUBLE),
    ];
    let literal = |(spelling, datatype): &(&str, xsd::Type)| {
        HeapTerm::typed_literal(*spelling, datatype.clone())
    };
    let mut expected = Vec::new();
    let mut tx = store.write().await.unwrap();
    for literal in canonical.iter().chain(&spelled_otherwise).map(literal) {
        tx.insert(quad(literal.clone())).await.unwrap();
        expected.push(quad(literal));
    }
    // In a named graph too.
    for literal in canonical.iter().map(literal) {
        let named = quad(literal).with_context(HeapTerm::iri("urn:g"));
        tx.insert(named.clone()).await.unwrap();
        expected.push(named);
    }
    // A typed value has no spelling, and is given its canonical one.
    tx.insert(quad(HeapTerm::typed_value(xsd::Value::from(1.5f64))))
        .await
        .unwrap();
    expected.push(quad(HeapTerm::typed_literal("1.5E0", xsd::DOUBLE)));
    tx.commit().await.unwrap();

    // Every literal comes back as it was spelled, wherever it was held.
    let tx = store.read().await.unwrap();
    let mut found = tx
        .r#match(HeapQuadPattern::default())
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    found.sort();
    expected.sort();
    expected.dedup();
    assert_eq!(found, expected);
    drop(tx);
    let count = |table: &'static str| {
        let conn = &conn;
        async move {
            // A store that keeps revisions keeps a removed statement's row,
            // closed: only the open rows are its statements.
            let open = if cfg!(feature = "revisions") {
                " WHERE r_to IS NULL"
            } else {
                ""
            };
            let sql = format!("SELECT count(*) FROM {table}{open}");
            let mut rows = conn.query(&sql, ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
        }
    };
    // The canonical spellings, and the typed value's, as numbers.
    assert_eq!(count("rdf_triple_num").await, 9);
    assert_eq!(count("rdf_quad_num").await, 9);
    assert_eq!(count("rdf_triple_str").await, 12);

    // And they are removed and deleted as any other statement is.
    let mut tx = store.write().await.unwrap();
    tx.remove(quad(literal(&canonical[4]))).await.unwrap();
    tx.delete(HeapQuadPattern::with_context(HeapTerm::iri("urn:g")))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count("rdf_triple_num").await, 8);
    assert_eq!(count("rdf_quad_num").await, 0);
}
