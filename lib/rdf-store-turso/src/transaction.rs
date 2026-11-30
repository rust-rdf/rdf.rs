// This is free and unencumbered software released into the public domain.

use super::{
    NodeId, TursoError,
    number::{self, Number},
};
use alloc::{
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
#[derive(Debug)]
pub struct TursoTransaction {
    pub(crate) tx: Tx,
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
    pub(crate) async fn begin(
        conn: &turso::Connection,
        dropped: &Arc<AtomicBool>,
    ) -> Result<Self, turso::Error> {
        let conn = conn.clone();
        if dropped.swap(false, Ordering::SeqCst) && !conn.is_autocommit()? {
            conn.execute("ROLLBACK", ()).await?;
        }
        conn.execute("BEGIN DEFERRED", ()).await?;
        Ok(Self {
            conn,
            dropped: dropped.clone(),
            finished: false,
        })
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

    async fn commit(self) -> Result<(), Self::Error> {
        Ok(self.tx.commit().await?)
    }

    async fn clear(&mut self) -> Result<(), Self::Error> {
        // Every statement goes. The interned nodes stay: they are no
        // statements, and later ones may use them again.
        for sql in [
            "DELETE FROM rdf_triple",
            "DELETE FROM rdf_triple_str",
            "DELETE FROM rdf_triple_num",
            "DELETE FROM rdf_quad",
            "DELETE FROM rdf_quad_str",
            "DELETE FROM rdf_quad_num",
        ] {
            self.tx.execute(sql, ()).await?;
        }
        Ok(())
    }

    async fn insert(
        &mut self,
        statement: impl Into<Self::Statement> + Send,
    ) -> Result<(), Self::Error> {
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
                self.insert_triple(g, s, p, o).await?;
            },
            o => {
                let (o_dt, o_lang, o_dir, o_val) = literal_row(&o)?;
                let o_num = number::number(&o_dt, o_val);
                let o_dt = self.intern_iri(&o_dt.iri_string()).await?;
                match o_num {
                    Some(o_num) => self.insert_triple_num(g, s, p, o_dt, o_num).await?,
                    None => {
                        self.insert_triple_str(g, s, p, o_dt, o_lang, o_dir, o_val)
                            .await?
                    },
                };
            },
        }
        Ok(())
    }

    async fn remove(
        &mut self,
        statement: impl Into<Self::Statement> + Send,
    ) -> Result<(), Self::Error> {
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
                self.delete_triple(g, s, p, o).await?;
            },
            o => {
                let (o_dt, o_lang, o_dir, o_val) = literal_row(&o)?;
                let o_num = number::number(&o_dt, o_val);
                let Some(o_dt) = self.find_node_id(0, &o_dt.iri_string()).await? else {
                    return Ok(());
                };
                match o_num {
                    Some(o_num) => self.delete_triple_num(g, s, p, o_dt, o_num).await?,
                    None => {
                        self.delete_triple_str(g, s, p, o_dt, o_lang, o_dir, o_val)
                            .await?
                    },
                }
            },
        }
        Ok(())
    }

    async fn delete(
        &mut self,
        pattern: impl Into<Self::StatementPattern> + Send,
    ) -> Result<(), Self::Error> {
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

impl TursoTransaction {
    /// Writes a statement whose object is a node, into the default graph or
    /// a named one.
    async fn insert_triple(
        &mut self,
        g: Option<NodeId>,
        s: NodeId,
        p: NodeId,
        o: NodeId,
    ) -> Result<bool, TursoError> {
        let count = match g {
            None => {
                self.tx
                    .execute(
                        "INSERT INTO rdf_triple (s, p, o) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
                        (s, p, o),
                    )
                    .await?
            },
            Some(g) => self
                .tx
                .execute(
                    "INSERT INTO rdf_quad (g, s, p, o) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
                    (g, s, p, o),
                )
                .await?,
        };
        Ok(count > 0)
    }

    /// Writes a statement whose object is a literal held as a number, into
    /// the default graph or a named one.
    async fn insert_triple_num(
        &mut self,
        g: Option<NodeId>,
        s: NodeId,
        p: NodeId,
        o_dt: NodeId,
        o_num: Number,
    ) -> Result<bool, TursoError> {
        let o_num = sql_number(o_num);
        let count = match g {
            None => {
                self.tx
                    .execute(
                        r#"
                        INSERT INTO rdf_triple_num (s, p, o_dt, o_val) VALUES (?, ?, ?, ?)
                          ON CONFLICT DO NOTHING
                        "#,
                        (s, p, o_dt, o_num),
                    )
                    .await?
            },
            Some(g) => {
                self.tx
                    .execute(
                        r#"
                        INSERT INTO rdf_quad_num (g, s, p, o_dt, o_val) VALUES (?, ?, ?, ?, ?)
                          ON CONFLICT DO NOTHING
                        "#,
                        (g, s, p, o_dt, o_num),
                    )
                    .await?
            },
        };
        Ok(count > 0)
    }

    /// Deletes a statement whose object is a literal held as a number, from
    /// the default graph or a named one.
    async fn delete_triple_num(
        &mut self,
        g: Option<NodeId>,
        s: NodeId,
        p: NodeId,
        o_dt: NodeId,
        o_num: Number,
    ) -> Result<(), TursoError> {
        let o_num = sql_number(o_num);
        match g {
            None => {
                self.tx
                    .execute(
                        r#"
                        DELETE FROM rdf_triple_num
                          WHERE s = ? AND p = ? AND o_dt = ? AND o_val = ?
                        "#,
                        (s, p, o_dt, o_num),
                    )
                    .await?
            },
            Some(g) => {
                self.tx
                    .execute(
                        r#"
                        DELETE FROM rdf_quad_num
                          WHERE g = ? AND s = ? AND p = ? AND o_dt = ? AND o_val = ?
                        "#,
                        (g, s, p, o_dt, o_num),
                    )
                    .await?
            },
        };
        Ok(())
    }

    /// Writes a statement whose object is a literal held by its spelling,
    /// into the default graph or a named one.
    #[allow(clippy::too_many_arguments)]
    async fn insert_triple_str(
        &mut self,
        g: Option<NodeId>,
        s: NodeId,
        p: NodeId,
        o_dt: NodeId,
        o_lang: &str,
        o_dir: i64,
        o_val: &str,
    ) -> Result<bool, TursoError> {
        let count = match g {
            None => {
                self.tx
                    .execute(
                        r#"
                        INSERT INTO rdf_triple_str (s, p, o_dt, o_lang, o_dir, o_val)
                          VALUES (?, ?, ?, ?, ?, ?)
                          ON CONFLICT DO NOTHING
                        "#,
                        (s, p, o_dt, o_lang, o_dir, o_val),
                    )
                    .await?
            },
            Some(g) => {
                self.tx
                    .execute(
                        r#"
                        INSERT INTO rdf_quad_str (g, s, p, o_dt, o_lang, o_dir, o_val)
                          VALUES (?, ?, ?, ?, ?, ?, ?)
                          ON CONFLICT DO NOTHING
                        "#,
                        (g, s, p, o_dt, o_lang, o_dir, o_val),
                    )
                    .await?
            },
        };
        Ok(count > 0)
    }

    /// Deletes a statement whose object is a node, from the default graph
    /// or a named one.
    async fn delete_triple(
        &mut self,
        g: Option<NodeId>,
        s: NodeId,
        p: NodeId,
        o: NodeId,
    ) -> Result<(), TursoError> {
        match g {
            None => {
                self.tx
                    .execute(
                        "DELETE FROM rdf_triple WHERE s = ? AND p = ? AND o = ?",
                        (s, p, o),
                    )
                    .await?
            },
            Some(g) => {
                self.tx
                    .execute(
                        "DELETE FROM rdf_quad WHERE g = ? AND s = ? AND p = ? AND o = ?",
                        (g, s, p, o),
                    )
                    .await?
            },
        };
        Ok(())
    }

    /// Deletes a statement whose object is a literal held by its spelling,
    /// from the default graph or a named one.
    #[allow(clippy::too_many_arguments)]
    async fn delete_triple_str(
        &mut self,
        g: Option<NodeId>,
        s: NodeId,
        p: NodeId,
        o_dt: NodeId,
        o_lang: &str,
        o_dir: i64,
        o_val: &str,
    ) -> Result<(), TursoError> {
        match g {
            None => {
                self.tx
                    .execute(
                        r#"
                        DELETE FROM rdf_triple_str
                          WHERE s = ? AND p = ? AND o_dt = ? AND o_lang = ? AND o_dir = ?
                            AND o_val = ?
                        "#,
                        (s, p, o_dt, o_lang, o_dir, o_val),
                    )
                    .await?
            },
            Some(g) => {
                self.tx
                    .execute(
                        r#"
                        DELETE FROM rdf_quad_str
                          WHERE g = ? AND s = ? AND p = ? AND o_dt = ? AND o_lang = ?
                            AND o_dir = ? AND o_val = ?
                        "#,
                        (g, s, p, o_dt, o_lang, o_dir, o_val),
                    )
                    .await?
            },
        };
        Ok(())
    }

    /// The id of a node, if the store has interned it.
    async fn find_node(&self, term: &HeapTerm) -> Result<Option<NodeId>, TursoError> {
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

    async fn intern_node(&mut self, term: &HeapTerm) -> Result<NodeId, TursoError> {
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
            let mut rows = self.tx.query(r#"
                SELECT ns.kind, ns.val, np.val, no.kind, no.val, NULL, NULL
                  FROM rdf_triple t
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                  JOIN rdf_node no ON t.o = no.id
                UNION ALL
                SELECT ns.kind, ns.val, np.val, no.kind, no.val, ng.kind, ng.val
                  FROM rdf_quad t
                  JOIN rdf_node ng ON t.g = ng.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                  JOIN rdf_node no ON t.o = no.id
            "#, ()).await?; // TODO: use the pattern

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
            let mut rows = self.tx.query(r#"
                SELECT ns.kind, ns.val, np.val, nd.val, nullif(t.o_lang, ''), t.o_dir, t.o_val,
                       NULL, NULL
                  FROM rdf_triple_str t
                  JOIN rdf_node nd ON t.o_dt = nd.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                UNION ALL
                SELECT ns.kind, ns.val, np.val, nd.val, nullif(t.o_lang, ''), t.o_dir, t.o_val,
                       ng.kind, ng.val
                  FROM rdf_quad_str t
                  JOIN rdf_node ng ON t.g = ng.id
                  JOIN rdf_node nd ON t.o_dt = nd.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
            "#, ()).await?; // TODO: use the pattern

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
            let mut rows = self.tx.query(r#"
                SELECT ns.kind, ns.val, np.val, nd.val, t.o_val, NULL, NULL
                  FROM rdf_triple_num t
                  JOIN rdf_node nd ON t.o_dt = nd.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
                UNION ALL
                SELECT ns.kind, ns.val, np.val, nd.val, t.o_val, ng.kind, ng.val
                  FROM rdf_quad_num t
                  JOIN rdf_node ng ON t.g = ng.id
                  JOIN rdf_node nd ON t.o_dt = nd.id
                  JOIN rdf_node ns ON t.s = ns.id
                  JOIN rdf_node np ON t.p = np.id
            "#, ()).await?; // TODO: use the pattern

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
fn literal_row(term: &HeapTerm) -> Result<(Datatype, &str, i64, &str), TursoError> {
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
