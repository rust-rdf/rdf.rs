// This is free and unencumbered software released into the public domain.

//! How a store that keeps revisions expunges, with the `revisions` feature.
//!
//! Removing a statement closes its rows, which stay as its history.
//! Expunging erases closed rows for good, and then collects the interned
//! nodes that nothing refers to any longer, as a garbage collection whose
//! roots are the rows that remain, the revisions' origins, and the columns
//! of an application's own tables that hold nodes.

use super::{NodeId, STATEMENT_TABLES, SqliteError, SqliteTransaction, id};
use alloc::{format, string::String, vec, vec::Vec};
use rdf_model::HeapTerm;

/// A column of an application's own table that holds ids of the store's
/// nodes, those of `rdf_node`, and so keeps those nodes when the store
/// expunges.
///
/// Expunging erases the nodes that nothing refers to any longer. The store
/// knows the references in its own tables, but not those in an
/// application's, which it names to [`SqliteTransaction::expunge`] by their
/// columns. Only a store that keeps revisions, with the `revisions`
/// feature, has this.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NodeColumn<'a> {
    table: &'a str,
    column: &'a str,
}

impl<'a> NodeColumn<'a> {
    /// The column `column` of the table `table`. Each name is taken as it
    /// is, quoted as an SQL identifier.
    pub const fn new(table: &'a str, column: &'a str) -> Self {
        Self { table, column }
    }
}

/// The columns of each statement table that hold nodes. A table that has a
/// graph column holds named graphs; the others hold the default graph.
const NODE_COLUMNS: [(&str, &[&str]); 6] = [
    ("rdf_triple", &["s", "p", "o"]),
    ("rdf_triple_str", &["s", "p", "o_dt"]),
    ("rdf_triple_num", &["s", "p", "o_dt"]),
    ("rdf_quad", &["g", "s", "p", "o"]),
    ("rdf_quad_str", &["g", "s", "p", "o_dt"]),
    ("rdf_quad_num", &["g", "s", "p", "o_dt"]),
];

/// Which graphs an expunge erases rows of.
enum Graphs {
    /// Every graph.
    Every,
    /// The default graph.
    Default,
    /// A named graph, by its node, if the store has interned it.
    Named(Option<NodeId>),
}

impl SqliteTransaction {
    /// Expunges the statements removed up to a time: erases for good the
    /// closed rows of a graph, or of every graph, that revisions stamped at
    /// or before `upto` removed, and then the interned nodes that nothing
    /// refers to any longer. Only a store that keeps revisions, with the
    /// `revisions` feature, has this.
    ///
    /// `graph` selects whose rows are erased: `None` every graph's,
    /// [`HeapTerm::DefaultGraph`] the default graph's, and an IRI or a
    /// blank node that named graph's. `upto` is a time of the store's
    /// clock, as `rdf_revision.time` holds it; `i64::MAX` reaches every
    /// revision, this one included. An open row stays, however old it is: a
    /// statement that holds is never expunged.
    ///
    /// A node stays while a row refers to it, open or closed, or a revision
    /// names it as its origin, or one of `roots` holds it: the columns of
    /// the application's own tables that hold nodes. Revisions stay too, as
    /// the record of who changed the store and when, though no row may
    /// refer to them any longer.
    ///
    /// An expunge is a change of the store, so it makes this transaction's
    /// revision, if it has none yet, and keeps it, even if nothing was
    /// erased. It returns the revision's id, by which the application's own
    /// tables can record the expunge.
    ///
    /// What is erased leaves the store, but not necessarily its file: the
    /// database may keep it in free pages until they are used again, unless
    /// it overwrites what it deletes.
    ///
    /// # Errors
    ///
    /// Returns [`SqliteError::ReadOnly`] if the transaction was begun to
    /// read, [`SqliteError::InvalidLiteralTerm`] if `graph` is a literal, and
    /// a database error if a root is no column of a table.
    pub async fn expunge(
        &mut self,
        graph: Option<&HeapTerm>,
        upto: i64,
        roots: &[NodeColumn<'_>],
    ) -> Result<i64, SqliteError> {
        self.ensure_writable()?;
        let graphs = match graph {
            None => Graphs::Every,
            Some(HeapTerm::DefaultGraph) => Graphs::Default,
            Some(g @ (HeapTerm::Iri(_) | HeapTerm::BNode(_))) => {
                Graphs::Named(self.find_node(g).await?)
            },
            Some(_) => return Err(SqliteError::InvalidLiteralTerm),
        };
        let revision = self.kept_revision().await?;
        let removed = "r_to IN (SELECT id FROM rdf_revision WHERE time <= ?1)";
        for (table, columns) in NODE_COLUMNS {
            let named = columns.contains(&"g");
            let mut values = vec![libsql::Value::Integer(upto)];
            let sql = match graphs {
                Graphs::Every => format!("DELETE FROM {table} WHERE {removed}"),
                Graphs::Default if !named => format!("DELETE FROM {table} WHERE {removed}"),
                Graphs::Named(Some(g)) if named => {
                    values.push(id(g));
                    format!("DELETE FROM {table} WHERE {removed} AND g = ?2")
                },
                _ => continue,
            };
            // A row that this revision closed may be erased too. The
            // revision's count of such rows then runs high, which does no
            // harm: it is kept as it commits, whatever its rows.
            self.tx.execute(&sql, values).await?;
        }
        self.collect_nodes(roots).await?;
        Ok(revision)
    }

    /// Erases the interned nodes that nothing refers to any longer: no row
    /// of a statement, open or closed, no revision as its origin, and none
    /// of the application's roots.
    async fn collect_nodes(&mut self, roots: &[NodeColumn<'_>]) -> Result<(), SqliteError> {
        let mut referred: Vec<String> = NODE_COLUMNS
            .iter()
            .flat_map(|(table, columns)| {
                columns
                    .iter()
                    .map(move |column| format!("SELECT {column} FROM {table}"))
            })
            .collect();
        referred.push("SELECT origin FROM rdf_revision WHERE origin IS NOT NULL".into());
        for root in roots {
            let (table, column) = (identifier(root.table), identifier(root.column));
            referred.push(format!(
                "SELECT {column} FROM {table} WHERE {column} IS NOT NULL"
            ));
        }
        let sql = format!(
            "DELETE FROM rdf_node WHERE id NOT IN ({})",
            referred.join(" UNION ALL ")
        );
        self.tx.execute(&sql, ()).await?;
        Ok(())
    }
}

/// A name quoted as an SQL identifier.
fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_node_columns_cover_every_statement_table() {
        let tables = NODE_COLUMNS.map(|(table, _)| table);
        assert_eq!(tables, STATEMENT_TABLES);
    }

    #[test]
    fn a_name_is_quoted_as_an_identifier() {
        assert_eq!(identifier("app_note"), r#""app_note""#);
        assert_eq!(identifier(r#"a"b"#), r#""a""b""#);
    }
}
