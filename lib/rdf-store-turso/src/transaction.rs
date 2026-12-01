// This is free and unencumbered software released into the public domain.

use super::{
    NodeId, TursoError,
    number::{self, Number},
};
use alloc::{
    format,
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};
use async_stream::stream;
use core::{
    ops::Deref,
    sync::atomic::{AtomicBool, Ordering},
};
use futures::{Stream, TryStreamExt, stream::select};
use rdf_model::{
    BaseDirection, Datatype, HeapQuad, HeapQuadPattern, HeapTerm, QuadPattern, StatementPattern,
};
use rdf_store::{ReadTransaction, WriteTransaction};

type Language = String; // TODO

/// A transaction on a [`TursoStore`](crate::TursoStore).
///
/// A literal is stored as it is spelled, and read back so: a typed literal
/// keeps its lexical form, even where it is not the canonical one. A typed
/// value has no spelling of its own, so it is stored by a canonical spelling
/// of its value, and read back as a typed literal of that spelling; a pattern
/// that holds a typed value matches it so. A number that is spelled
/// canonically, and that SQLite holds exactly, is held as a number, and
/// read back spelled canonically again. A typed literal of `xsd:string`
/// is the same RDF term as the plain string, and is held and read back as
/// that.
///
/// A transaction begun to read, by `read`, changes nothing. As in RDF.rs's
/// other stores, whatever would change the store is refused there as
/// [`TursoError::ReadOnly`], even where it would change nothing, and its
/// [`connection`](Self::connection) refuses to change the database. It
/// still ends by being committed, rolled back, or dropped.
///
/// In a store that keeps revisions, a write transaction that changes
/// something is a revision of the store, and reads see only the
/// statements that hold; see [`TursoStore`](crate::TursoStore).
#[derive(Debug)]
pub struct TursoTransaction {
    pub(crate) tx: Tx,
    /// Whether the transaction was begun to write, by `write`. One begun to
    /// read changes nothing.
    pub(crate) writable: bool,
    /// The revision that this transaction makes, in a store that keeps
    /// revisions.
    #[cfg(feature = "revisions")]
    pub(crate) revision: crate::revision::Revision,
}

/// A transaction that holds its own handle on the store's connection, as a
/// libsql transaction does. Turso's own transaction type borrows the
/// connection, and so could not outlive the call that began it.
#[derive(Debug)]
pub(crate) struct Tx {
    conn: turso::Connection,
    /// Shared with the store, and set if this transaction is dropped before
    /// it is finished.
    dropped: Arc<AtomicBool>,
    finished: bool,
}

impl Tx {
    /// Begins a transaction, first rolling back one that was dropped
    /// unfinished. Only that one is rolled back: a transaction that is still
    /// held makes this fail instead, and one whose commit went through
    /// before it was dropped is left as it is.
    ///
    /// Once the transaction has begun, its connection may change the
    /// database only if it is to write, as [`query_only`] says.
    pub(crate) async fn begin(
        conn: &turso::Connection,
        dropped: &Arc<AtomicBool>,
        writable: bool,
    ) -> Result<Self, turso::Error> {
        let conn = conn.clone();
        if dropped.swap(false, Ordering::SeqCst) && !conn.is_autocommit()? {
            conn.execute("ROLLBACK", ()).await?;
        }
        conn.execute("BEGIN DEFERRED", ()).await?;
        let tx = Self {
            conn,
            dropped: dropped.clone(),
            finished: false,
        };
        // Should this fail, the transaction is rolled back once dropped.
        tx.conn.execute(query_only(writable), ()).await?;
        Ok(tx)
    }

    async fn commit(mut self) -> Result<(), turso::Error> {
        self.conn.execute("COMMIT", ()).await?;
        self.finished = true;
        Ok(())
    }

    async fn rollback(mut self) -> Result<(), turso::Error> {
        self.conn.execute("ROLLBACK", ()).await?;
        self.finished = true;
        Ok(())
    }
}

impl Deref for Tx {
    type Target = turso::Connection;

    fn deref(&self) -> &Self::Target {
        &self.conn
    }
}

impl Drop for Tx {
    fn drop(&mut self) {
        if !self.finished {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }
}

impl WriteTransaction for TursoTransaction {
    type Error = TursoError;
    type Term = HeapTerm; // TODO
    type Statement = HeapQuad; // TODO
    type StatementPattern = HeapQuadPattern; // TODO

    async fn rollback(self) -> Result<(), Self::Error> {
        Ok(self.tx.rollback().await?)
    }

    async fn commit(mut self) -> Result<(), Self::Error> {
        self.finish().await?;
        Ok(self.tx.commit().await?)
    }

    async fn clear(&mut self) -> Result<(), Self::Error> {
        self.ensure_writable()?;
        // Every statement goes. The interned nodes stay: they are no
        // statements, and later ones may use them again.
        self.clear_rows().await
    }

    async fn insert(
        &mut self,
        statement: impl Into<Self::Statement> + Send,
    ) -> Result<(), Self::Error> {
        self.ensure_writable()?;
        use HeapTerm::*;
        let statement = statement.into();
        check(&statement)?;
        let g = match named_graph(&statement) {
            Some(g) => Some(self.intern_node(g).await?),
            None => None,
        };
        let s = self.intern_node(statement.subject()).await?;
        let p = self.intern_node(statement.predicate()).await?;
        match stored_form(statement.object().clone()) {
            o @ (Iri(_) | BNode(_)) => {
                let o = self.intern_node(&o).await?;
                self.insert_row(node_row(g, s, p, o)).await?;
            },
            o => {
                let (o_dt, o_lang, o_dir, o_val) = literal_parts(&o)?;
                let o_num = number::number(&o_dt, o_val);
                let o_dt = self.intern_iri(&o_dt.iri_string()).await?;
                let row = match o_num {
                    Some(o_num) => number_row(g, s, p, o_dt, o_num),
                    None => string_row(g, s, p, o_dt, o_lang, o_dir, o_val),
                };
                self.insert_row(row).await?;
            },
        }
        Ok(())
    }

    async fn remove(
        &mut self,
        statement: impl Into<Self::Statement> + Send,
    ) -> Result<(), Self::Error> {
        self.ensure_writable()?;
        use HeapTerm::*;
        let statement = statement.into();
        check(&statement)?;
        // A statement whose terms were never interned was never stored, so
        // there is nothing to remove; nor is anything interned by asking.
        let g = match named_graph(&statement) {
            Some(g) => match self.find_node(g).await? {
                Some(g) => Some(g),
                None => return Ok(()),
            },
            None => None,
        };
        let Some(s) = self.find_node(statement.subject()).await? else {
            return Ok(());
        };
        let Some(p) = self.find_node(statement.predicate()).await? else {
            return Ok(());
        };
        match stored_form(statement.object().clone()) {
            o @ (Iri(_) | BNode(_)) => {
                let Some(o) = self.find_node(&o).await? else {
                    return Ok(());
                };
                self.remove_row(node_row(g, s, p, o)).await?;
            },
            o => {
                let (o_dt, o_lang, o_dir, o_val) = literal_parts(&o)?;
                let o_num = number::number(&o_dt, o_val);
                let Some(o_dt) = self.find_node_id(0, &o_dt.iri_string()).await? else {
                    return Ok(());
                };
                let row = match o_num {
                    Some(o_num) => number_row(g, s, p, o_dt, o_num),
                    None => string_row(g, s, p, o_dt, o_lang, o_dir, o_val),
                };
                self.remove_row(row).await?;
            },
        }
        Ok(())
    }

    async fn delete(
        &mut self,
        pattern: impl Into<Self::StatementPattern> + Send,
    ) -> Result<(), Self::Error> {
        self.ensure_writable()?;
        // The statements that match are found first, and then removed one by
        // one, all within this transaction.
        let matching: Vec<HeapQuad> = self.r#match(pattern.into()).try_collect().await?;
        for statement in matching {
            self.remove(statement).await?;
        }
        Ok(())
    }
}

impl ReadTransaction for TursoTransaction {
    type Error = TursoError;
    type Term = HeapTerm; // TODO
    type Statement = HeapQuad; // TODO
    type StatementPattern = HeapQuadPattern; // TODO

    fn r#match(
        &self,
        pattern: impl Into<Self::StatementPattern>,
    ) -> impl Stream<Item = Result<Self::Statement, Self::Error>> {
        // A typed value is held by its lexical form, so it is matched by it.
        let (s, p, o, g) = pattern.into().into_inner();
        let pattern = QuadPattern::new(s, p, o.map(stored_form), g);
        let nodes = self.match_nodes(pattern.clone());
        let strings = self.match_strings(pattern.clone());
        let numbers = self.match_numbers(pattern.clone());
        select(nodes, select(strings, numbers))
    }
}

/// How a store that keeps no revisions writes statements: a statement's row
/// is written as it is added, and deleted as it is removed. A store that
/// keeps revisions writes them as the `revision` module says.
#[cfg(not(feature = "revisions"))]
impl TursoTransaction {
    /// Writes a statement's row, unless its table holds it already.
    async fn insert_row(&mut self, row: Row) -> Result<(), TursoError> {
        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({}) ON CONFLICT DO NOTHING",
            row.table,
            row.columns.join(", "),
            row.parameters(),
        );
        self.tx.execute(&sql, row.values).await?;
        Ok(())
    }

    /// Deletes a statement's row, if its table holds it.
    async fn remove_row(&mut self, row: Row) -> Result<(), TursoError> {
        let sql = format!("DELETE FROM {} WHERE {}", row.table, row.matching());
        self.tx.execute(&sql, row.values).await?;
        Ok(())
    }

    /// Deletes every statement's row.
    async fn clear_rows(&mut self) -> Result<(), TursoError> {
        for table in STATEMENT_TABLES {
            self.tx.execute(&format!("DELETE FROM {table}"), ()).await?;
        }
        Ok(())
    }

    /// Does what is left to do before the transaction commits: nothing.
    async fn finish(&mut self) -> Result<(), TursoError> {
        Ok(())
    }
}

impl TursoTransaction {
    /// The database connection that this transaction runs on, to read and
    /// write an application's own tables within the transaction, so that
    /// they commit or roll back together with the store's changes.
    ///
    /// What runs on the connection is part of this transaction until it
    /// ends. End it only by committing or rolling it back, never by a
    /// statement such as `COMMIT` on the connection, and change the store's
    /// own tables, whose names begin with `rdf_`, only through the
    /// transaction. In a transaction begun to read, the connection refuses
    /// to change the database: the store turns SQLite's `query_only` pragma
    /// on as such a transaction begins, and off as one begun to write does.
    pub fn connection(&self) -> &turso::Connection {
        &self.tx
    }

    /// Refuses a change unless the transaction was begun to write.
    pub(crate) fn ensure_writable(&self) -> Result<(), TursoError> {
        match self.writable {
            true => Ok(()),
            false => Err(TursoError::ReadOnly),
        }
    }

    /// The id that the store holds a node by, an IRI or a blank node, if it
    /// has interned the node: the id of its row of `rdf_node`, by which an
    /// application's own tables can refer to it. Looking a node up changes
    /// nothing, whether the transaction was begun to read or to write.
    ///
    /// # Errors
    ///
    /// Returns [`TursoError::InvalidLiteralTerm`] for a literal, and
    /// [`TursoError::InvalidDefaultGraphTerm`] for the default-graph marker.
    pub async fn lookup(&self, node: &HeapTerm) -> Result<Option<NodeId>, TursoError> {
        match node {
            HeapTerm::Iri(_) | HeapTerm::BNode(_) => self.find_node(node).await,
            HeapTerm::DefaultGraph => Err(TursoError::InvalidDefaultGraphTerm),
            _ => Err(TursoError::InvalidLiteralTerm),
        }
    }

    /// Interns a node, an IRI or a blank node, unless the store has
    /// interned it already, and gives the id that the store holds it by,
    /// as [`lookup`](Self::lookup) does. An id is never given to another
    /// node, even once its own is gone.
    ///
    /// Only a transaction begun to write records a new node. One begun to
    /// read changes nothing at all: it gives the id of a node that the
    /// store has interned already, and refuses any other.
    ///
    /// A node is no statement, so interning one changes no statement, and
    /// in a store that keeps revisions makes no revision. Expunging erases
    /// the nodes that nothing refers to any longer, and knows an
    /// application's references only by the columns that it names to
    /// `expunge`.
    ///
    /// # Errors
    ///
    /// Returns [`TursoError::ReadOnly`] for a node that the store has not
    /// interned, if the transaction was begun to read;
    /// [`TursoError::InvalidLiteralTerm`] for a literal; and
    /// [`TursoError::InvalidDefaultGraphTerm`] for the default-graph marker.
    pub async fn intern(&mut self, node: &HeapTerm) -> Result<NodeId, TursoError> {
        if !self.writable {
            return self.lookup(node).await?.ok_or(TursoError::ReadOnly);
        }
        self.intern_node(node).await
    }

    /// What a pattern's bound terms say of the rows that can match it, or
    /// `None` if none can: a bound node that the store has not interned is
    /// in no statement, nor is a literal as a subject, predicate, or graph.
    async fn bound(
        &self,
        pattern: &impl StatementPattern<Term = HeapTerm>,
    ) -> Result<Option<Bound>, TursoError> {
        let mut nodes = [None, None];
        for (slot, term) in nodes
            .iter_mut()
            .zip([pattern.subject(), pattern.predicate()])
        {
            if let Some(term) = term {
                match self.find_node(term).await? {
                    Some(node) => *slot = Some(node),
                    None => return Ok(None),
                }
            }
        }
        let o = match pattern.object() {
            None => None,
            Some(term @ (HeapTerm::Iri(_) | HeapTerm::BNode(_))) => {
                match self.find_node(term).await? {
                    Some(node) => Some(Object::Node(node)),
                    None => return Ok(None),
                }
            },
            Some(_) => Some(Object::Literal),
        };
        let g = match pattern.context() {
            _ if pattern.is_default_graph() => Some(None),
            None => None,
            Some(term) => match self.find_node(term).await? {
                Some(node) => Some(Some(node)),
                None => return Ok(None),
            },
        };
        let [s, p] = nodes;
        Ok(Some(Bound { s, p, o, g }))
    }

    /// The id of a node, if the store has interned it.
    pub(crate) async fn find_node(&self, term: &HeapTerm) -> Result<Option<NodeId>, TursoError> {
        match term {
            HeapTerm::Iri(val) => self.find_node_id(0, val).await,
            HeapTerm::BNode(val) => self.find_node_id(1, val).await,
            _ => Ok(None),
        }
    }

    /// The id of the node of a kind and a value, if the store has interned
    /// it.
    async fn find_node_id(&self, kind: i64, val: &str) -> Result<Option<NodeId>, TursoError> {
        let mut rows = self
            .tx
            .query(
                "SELECT id FROM rdf_node WHERE kind = ? AND val = ?",
                (kind, val),
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(Some(row.get::<NodeId>(0)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn intern_node(&mut self, term: &HeapTerm) -> Result<NodeId, TursoError> {
        Ok(match term {
            HeapTerm::Iri(val) => self.intern_iri(val).await?,
            HeapTerm::BNode(val) => self.intern_bnode(val).await?,
            HeapTerm::DefaultGraph => return Err(TursoError::InvalidDefaultGraphTerm),
            HeapTerm::String(_)
            | HeapTerm::TaggedString(_, _, _)
            | HeapTerm::TypedValue(_)
            | HeapTerm::TypedLiteral(_, _) => return Err(TursoError::InvalidLiteralTerm),
        })
    }

    async fn intern_iri(&mut self, val: &str) -> Result<NodeId, TursoError> {
        let mut rows = self
            .tx
            .query(
                r#"
                INSERT INTO rdf_node (kind, val) VALUES (?, ?)
                  ON CONFLICT (kind, val) DO
                    UPDATE SET kind = excluded.kind RETURNING id
                "#,
                (0, val),
            )
            .await?;
        let row = rows.next().await?.expect("should return a row");
        row.get::<NodeId>(0).map_err(|e| e.into())
    }

    async fn intern_bnode(&mut self, val: &str) -> Result<NodeId, TursoError> {
        let mut rows = self
            .tx
            .query(
                r#"
                INSERT INTO rdf_node (kind, val) VALUES (?, ?)
                  ON CONFLICT (kind, val) DO
                    UPDATE SET kind = excluded.kind RETURNING id
                "#,
                (1, val),
            )
            .await?;
        let row = rows.next().await?.expect("should return a row");
        row.get::<NodeId>(0).map_err(|e| e.into())
    }

    /// The statements whose object is a node, in the default graph and in
    /// named ones, that match a pattern.
    fn match_nodes(
        &self,
        pattern: impl StatementPattern<Term = HeapTerm>,
    ) -> impl Stream<Item = Result<HeapQuad, TursoError>> {
        stream! {
            let Some(bound) = self.bound(&pattern).await? else {
                return;
            };
            let triples = bound.conditions(false, true).map(|(clause, values)| {
                (format!(r#"
                {SELECT} ns.kind, ns.val, np.val, no.kind, no.val, NULL, NULL
                  FROM rdf_triple t
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                  JOIN rdf_node no ON t.o = no.id
                  {clause}"#), values)
            });
            let quads = bound.conditions(true, true).map(|(clause, values)| {
                (format!(r#"
                {SELECT} ns.kind, ns.val, np.val, no.kind, no.val, ng.kind, ng.val
                  FROM rdf_quad t
                  JOIN rdf_node ng ON t.g = ng.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                  JOIN rdf_node no ON t.o = no.id
                  {clause}"#), values)
            });
            let Some((sql, values)) = union([triples, quads]) else {
                return;
            };
            let mut rows = self.tx.query(&sql, values).await?;

            while let Some(row) = rows.next().await? {
                let s = node(row.get::<i64>(0)?, row.get::<String>(1)?)?;
                let p = HeapTerm::iri(row.get::<String>(2)?);
                let o = node(row.get::<i64>(3)?, row.get::<String>(4)?)?;
                let g = graph(row.get::<Option<i64>>(5)?, row.get::<Option<String>>(6)?)?;
                if pattern.matches(&s, &p, &o, g.as_ref()) {
                    yield Ok(HeapQuad::new(s, p, o, g));
                }
            }
        }
    }

    /// The statements whose object is a literal held by its spelling, in the
    /// default graph and in named ones, that match a pattern.
    fn match_strings(
        &self,
        pattern: impl StatementPattern<Term = HeapTerm>,
    ) -> impl Stream<Item = Result<HeapQuad, TursoError>> {
        stream! {
            let Some(bound) = self.bound(&pattern).await? else {
                return;
            };
            let triples = bound.conditions(false, false).map(|(clause, values)| {
                (format!(r#"
                {SELECT} ns.kind, ns.val, np.val, nd.val, nullif(t.o_lang, ''), t.o_dir, t.o_val,
                       NULL, NULL
                  FROM rdf_triple_str t
                  JOIN rdf_node nd ON t.o_dt = nd.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                  {clause}"#), values)
            });
            let quads = bound.conditions(true, false).map(|(clause, values)| {
                (format!(r#"
                {SELECT} ns.kind, ns.val, np.val, nd.val, nullif(t.o_lang, ''), t.o_dir, t.o_val,
                       ng.kind, ng.val
                  FROM rdf_quad_str t
                  JOIN rdf_node ng ON t.g = ng.id
                  JOIN rdf_node nd ON t.o_dt = nd.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                  {clause}"#), values)
            });
            let Some((sql, values)) = union([triples, quads]) else {
                return;
            };
            let mut rows = self.tx.query(&sql, values).await?;

            while let Some(row) = rows.next().await? {
                let s = node(row.get::<i64>(0)?, row.get::<String>(1)?)?;
                let p = HeapTerm::iri(row.get::<String>(2)?);
                let o_dt = Datatype::from_iri(row.get::<String>(3)?);
                let o_lang = row.get::<Option<Language>>(4)?;
                let o_dir = row.get::<i64>(5)?;
                let o_val = row.get::<String>(6)?;
                let o = literal(o_dt, o_lang, o_dir, o_val)?;
                let g = graph(row.get::<Option<i64>>(7)?, row.get::<Option<String>>(8)?)?;
                if pattern.matches(&s, &p, &o, g.as_ref()) {
                    yield Ok(HeapQuad::new(s, p, o, g));
                }
            }
        }
    }

    /// The statements whose object is a number, in the default graph and in
    /// named ones, that match a pattern.
    fn match_numbers(
        &self,
        pattern: impl StatementPattern<Term = HeapTerm>,
    ) -> impl Stream<Item = Result<HeapQuad, TursoError>> {
        stream! {
            let Some(bound) = self.bound(&pattern).await? else {
                return;
            };
            let triples = bound.conditions(false, false).map(|(clause, values)| {
                (format!(r#"
                {SELECT} ns.kind, ns.val, np.val, nd.val, t.o_val, NULL, NULL
                  FROM rdf_triple_num t
                  JOIN rdf_node nd ON t.o_dt = nd.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                  {clause}"#), values)
            });
            let quads = bound.conditions(true, false).map(|(clause, values)| {
                (format!(r#"
                {SELECT} ns.kind, ns.val, np.val, nd.val, t.o_val, ng.kind, ng.val
                  FROM rdf_quad_num t
                  JOIN rdf_node ng ON t.g = ng.id
                  JOIN rdf_node nd ON t.o_dt = nd.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                  {clause}"#), values)
            });
            let Some((sql, values)) = union([triples, quads]) else {
                return;
            };
            let mut rows = self.tx.query(&sql, values).await?;

            while let Some(row) = rows.next().await? {
                let s = node(row.get::<i64>(0)?, row.get::<String>(1)?)?;
                let p = HeapTerm::iri(row.get::<String>(2)?);
                let o_dt = Datatype::from_iri(row.get::<String>(3)?);
                let o_num = row_number(row.get_value(4)?)?;
                let Some(o_val) = number::lexical(&o_dt, o_num) else {
                    Err(TursoError::InvalidNumber)?
                };
                let o = HeapTerm::TypedLiteral(o_val, o_dt);
                let g = graph(row.get::<Option<i64>>(5)?, row.get::<Option<String>>(6)?)?;
                if pattern.matches(&s, &p, &o, g.as_ref()) {
                    yield Ok(HeapQuad::new(s, p, o, g));
                }
            }
        }
    }
}

/// How a read selects from a statement table, `t`: every row, as each is a
/// statement.
#[cfg(not(feature = "revisions"))]
const SELECT: &str = "SELECT";
#[cfg(not(feature = "revisions"))]
const HOLDING: Option<&str> = None;

/// How a read selects from a statement table, `t`, in a store that keeps
/// revisions: only open rows, whose statements hold, and each statement
/// once, as more than one open row may hold it.
#[cfg(feature = "revisions")]
const SELECT: &str = "SELECT DISTINCT";
#[cfg(feature = "revisions")]
const HOLDING: Option<&str> = Some("t.r_to IS NULL");

/// What a pattern's bound terms say of the rows that can match it, by the
/// ids of their nodes. A literal object is left to be matched in Rust.
struct Bound {
    s: Option<NodeId>,
    p: Option<NodeId>,
    o: Option<Object>,
    /// `None` for any graph, `Some(None)` for the default graph, and
    /// `Some(Some(g))` for the named graph `g`.
    g: Option<Option<NodeId>>,
}

/// A pattern's bound object: a node, by its id, or a literal.
enum Object {
    Node(NodeId),
    Literal,
}

impl Bound {
    /// The `WHERE` clause on a statement table's rows, `t`, that a match
    /// must meet, with its values: `None` if the table can hold no match.
    /// `named` says whether the table holds named graphs, and `nodes`
    /// whether its objects are nodes.
    fn conditions(&self, named: bool, nodes: bool) -> Option<(String, Vec<turso::Value>)> {
        let mut conditions: Vec<&str> = HOLDING.into_iter().collect();
        let mut values = Vec::new();
        match self.g {
            None => {},
            Some(None) if named => return None,
            Some(Some(_)) if !named => return None,
            Some(None) => {},
            Some(Some(g)) => {
                conditions.push("t.g = ?");
                values.push(id(g));
            },
        }
        for (column, node) in [("t.s = ?", self.s), ("t.p = ?", self.p)] {
            if let Some(node) = node {
                conditions.push(column);
                values.push(id(node));
            }
        }
        match self.o {
            None => {},
            Some(Object::Node(_)) if !nodes => return None,
            Some(Object::Literal) if nodes => return None,
            Some(Object::Node(o)) => {
                conditions.push("t.o = ?");
                values.push(id(o));
            },
            Some(Object::Literal) => {},
        }
        let clause = match conditions.is_empty() {
            true => String::new(),
            false => format!("WHERE {}", conditions.join(" AND ")),
        };
        Some((clause, values))
    }
}

/// Joins the parts of a query, each a `SELECT` with its values, whose
/// tables can hold a match: `None` if none can.
fn union(
    parts: impl IntoIterator<Item = Option<(String, Vec<turso::Value>)>>,
) -> Option<(String, Vec<turso::Value>)> {
    let (selects, values): (Vec<String>, Vec<Vec<turso::Value>>) =
        parts.into_iter().flatten().unzip();
    match selects.is_empty() {
        true => None,
        false => Some((selects.join("\nUNION ALL"), values.concat())),
    }
}

/// The tables that hold statements: those of the default graph, and those
/// of named graphs.
pub(crate) const STATEMENT_TABLES: [&str; 6] = [
    "rdf_triple",
    "rdf_triple_str",
    "rdf_triple_num",
    "rdf_quad",
    "rdf_quad_str",
    "rdf_quad_num",
];

/// The pragma that sets whether a transaction's connection may change the
/// database: only for a transaction begun to write. It is set once the
/// transaction has begun, not before, so that a transaction still held,
/// which keeps another from beginning, keeps its own setting too.
pub(crate) fn query_only(writable: bool) -> &'static str {
    match writable {
        true => "PRAGMA query_only = 0",
        false => "PRAGMA query_only = 1",
    }
}

/// The name of the graph that a statement is in, unless it is in the
/// default graph, which the default-graph marker stands for too.
fn named_graph(statement: &HeapQuad) -> Option<&HeapTerm> {
    statement
        .context()
        .filter(|graph| !matches!(graph, HeapTerm::DefaultGraph))
}

/// The graph that a row's statement is in: a named graph, by the node that
/// names it, or the default graph, as no graph at all.
fn graph(kind: Option<i64>, value: Option<String>) -> Result<Option<HeapTerm>, TursoError> {
    match (kind, value) {
        (Some(kind), Some(value)) => node(kind, value).map(Some),
        _ => Ok(None),
    }
}

/// The node that an `rdf_node` row holds, by its kind: 0 for an IRI, and 1
/// for a blank node, whose identifier is kept as it was given. Kind 2 is
/// set aside for RDF 1.2's triple terms, which the model's terms cannot
/// hold yet.
fn node(kind: i64, value: String) -> Result<HeapTerm, TursoError> {
    match kind {
        0 => Ok(HeapTerm::Iri(value)),
        1 => Ok(HeapTerm::BNode(value)),
        2 => Err(TursoError::UnsupportedTripleTerm),
        _ => Err(TursoError::UnknownNodeKind(kind)),
    }
}

/// Refuses, before anything is written, a statement that the store cannot
/// hold as it was given: one whose subject or graph name is a literal, or
/// whose predicate is not an IRI.
fn check(statement: &HeapQuad) -> Result<(), TursoError> {
    use HeapTerm::*;
    match statement.context() {
        None | Some(Iri(_) | BNode(_) | DefaultGraph) => {},
        Some(_) => return Err(TursoError::InvalidLiteralTerm),
    }
    match statement.subject() {
        Iri(_) | BNode(_) => {},
        DefaultGraph => return Err(TursoError::InvalidDefaultGraphTerm),
        _ => return Err(TursoError::InvalidLiteralTerm),
    }
    match statement.predicate() {
        Iri(_) => {},
        DefaultGraph => return Err(TursoError::InvalidDefaultGraphTerm),
        _ => return Err(TursoError::InvalidPredicateTerm),
    }
    match statement.object() {
        DefaultGraph => Err(TursoError::InvalidDefaultGraphTerm),
        _ => Ok(()),
    }
}

/// A term in the form that the store holds it in. A typed value is held as
/// a typed literal of a canonical spelling of its value, and a typed literal of
/// `xsd:string` as the plain string that it is; every other term, as it is.
fn stored_form(term: HeapTerm) -> HeapTerm {
    match term {
        HeapTerm::TypedValue(value) => {
            let datatype = Datatype::from_iri(value.r#type().iri_string());
            let lexical = number::respell(&datatype, value.to_string());
            stored_form(HeapTerm::TypedLiteral(lexical, datatype))
        },
        HeapTerm::TypedLiteral(value, Datatype::Xsd(xsd::STRING)) => HeapTerm::String(value),
        term => term,
    }
}

/// The datatype, language tag, base direction, and lexical form that the
/// store holds a literal by, in its stored form. Every literal has a
/// datatype: a plain string, `xsd:string`; a language string,
/// `rdf:langString`; and one with a base direction, `rdf:dirLangString`.
/// Without a language tag, the tag is empty; without a base direction, the
/// direction is 0, and otherwise 1 for left to right and 2 for right to
/// left.
fn literal_parts(term: &HeapTerm) -> Result<(Datatype, &str, i64, &str), TursoError> {
    Ok(match term {
        HeapTerm::String(value) => (Datatype::Xsd(xsd::STRING), "", 0, value),
        HeapTerm::TaggedString(value, language, None) => {
            (Datatype::RdfLangString, language.as_str(), 0, value)
        },
        HeapTerm::TaggedString(value, language, Some(direction)) => {
            let direction = match direction {
                BaseDirection::Ltr => 1,
                BaseDirection::Rtl => 2,
            };
            (
                Datatype::RdfDirLangString,
                language.as_str(),
                direction,
                value,
            )
        },
        HeapTerm::TypedLiteral(value, datatype) => (datatype.clone(), "", 0, value),
        HeapTerm::TypedValue(_) => unreachable!("a typed value is held as a typed literal"),
        HeapTerm::Iri(_) | HeapTerm::BNode(_) => unreachable!("a node is no literal"),
        HeapTerm::DefaultGraph => return Err(TursoError::InvalidDefaultGraphTerm),
    })
}

/// The literal that a row holds, as it was written: its spelling is kept,
/// not parsed away. A plain string and a language string, with or without
/// a base direction, come back as such, and every other literal as a typed
/// literal.
fn literal(
    datatype: Datatype,
    language: Option<Language>,
    direction: i64,
    value: String,
) -> Result<HeapTerm, TursoError> {
    let direction = match direction {
        0 => None,
        1 => Some(BaseDirection::Ltr),
        2 => Some(BaseDirection::Rtl),
        _ => return Err(TursoError::UnknownBaseDirection(direction)),
    };
    Ok(match (datatype, language, direction) {
        (Datatype::Xsd(xsd::STRING), None, None) => HeapTerm::String(value),
        (Datatype::RdfLangString, Some(language), None) => {
            HeapTerm::TaggedString(value, language, None)
        },
        (Datatype::RdfDirLangString, Some(language), Some(direction)) => {
            HeapTerm::TaggedString(value, language, Some(direction))
        },
        (datatype, _, _) => HeapTerm::TypedLiteral(value, datatype),
    })
}

/// A number as the driver binds it.
fn sql_number(number: Number) -> turso::Value {
    match number {
        Number::Integer(value) => turso::Value::Integer(value),
        Number::Real(value) => turso::Value::Real(value),
    }
}

/// A number as the driver gives it back from a `_num` table.
fn row_number(value: turso::Value) -> Result<Number, TursoError> {
    match value {
        turso::Value::Integer(value) => Ok(Number::Integer(value)),
        turso::Value::Real(value) => Ok(Number::Real(value)),
        _ => Err(TursoError::InvalidNumber),
    }
}

/// A statement as a row of one of the statement tables. A statement in the
/// default graph is a row of a table without a graph column, `rdf_triple`
/// or its like; one in a named graph, of a table with one, `rdf_quad` or
/// its like. The object decides which of each: a node, a number, or a
/// literal held by its spelling.
pub(crate) struct Row {
    pub(crate) table: &'static str,
    pub(crate) columns: &'static [&'static str],
    pub(crate) values: Vec<turso::Value>,
}

impl Row {
    /// The row of a statement that is in the named graph `g`, if any, and
    /// otherwise in the default graph.
    fn new(
        g: Option<NodeId>,
        tables: [&'static str; 2],
        columns: &'static [&'static str],
        mut values: Vec<turso::Value>,
    ) -> Self {
        // The columns begin with the graph's, which a triple table lacks.
        match g {
            None => Self {
                table: tables[0],
                columns: &columns[1..],
                values,
            },
            Some(g) => {
                values.insert(0, id(g));
                Self {
                    table: tables[1],
                    columns,
                    values,
                }
            },
        }
    }

    /// The parameters that the statement's values are bound to, numbered
    /// in the order of its columns.
    pub(crate) fn parameters(&self) -> String {
        let parameters: Vec<_> = (1..=self.columns.len()).map(|i| format!("?{i}")).collect();
        parameters.join(", ")
    }

    /// The condition that the statement's rows meet, with its values bound
    /// to the parameters numbered in the order of its columns.
    pub(crate) fn matching(&self) -> String {
        let columns = self.columns.iter().enumerate();
        let columns: Vec<_> = columns.map(|(i, c)| format!("{c} = ?{}", i + 1)).collect();
        columns.join(" AND ")
    }
}

/// The row of a statement whose object is a node.
fn node_row(g: Option<NodeId>, s: NodeId, p: NodeId, o: NodeId) -> Row {
    let values = alloc::vec![id(s), id(p), id(o)];
    Row::new(g, ["rdf_triple", "rdf_quad"], &["g", "s", "p", "o"], values)
}

/// The row of a statement whose object is a literal held as a number.
fn number_row(g: Option<NodeId>, s: NodeId, p: NodeId, o_dt: NodeId, o_num: Number) -> Row {
    let values = alloc::vec![id(s), id(p), id(o_dt), sql_number(o_num)];
    let columns = &["g", "s", "p", "o_dt", "o_val"];
    Row::new(g, ["rdf_triple_num", "rdf_quad_num"], columns, values)
}

/// The row of a statement whose object is a literal held by its spelling.
fn string_row(
    g: Option<NodeId>,
    s: NodeId,
    p: NodeId,
    o_dt: NodeId,
    o_lang: &str,
    o_dir: i64,
    o_val: &str,
) -> Row {
    let values = alloc::vec![
        id(s),
        id(p),
        id(o_dt),
        turso::Value::Text(o_lang.into()),
        turso::Value::Integer(o_dir),
        turso::Value::Text(o_val.into()),
    ];
    let columns = &["g", "s", "p", "o_dt", "o_lang", "o_dir", "o_val"];
    Row::new(g, ["rdf_triple_str", "rdf_quad_str"], columns, values)
}

/// A node's id as the driver binds it. It is a row id, which SQLite keeps
/// as a positive signed 64-bit integer.
pub(crate) fn id(id: NodeId) -> turso::Value {
    turso::Value::Integer(id as i64)
}
