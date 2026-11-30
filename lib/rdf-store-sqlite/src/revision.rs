// This is free and unencumbered software released into the public domain.

//! How a store keeps revisions, with the `revisions` feature.
//!
//! A write transaction that changes something is a revision: a row of
//! `rdf_revision`, made at the transaction's first change and stamped by
//! the store's clock. Each of a statement's rows names the revision that
//! added it, `r_from`, and the one that removed it, `r_to`. A row is open
//! until it is removed, and a statement holds while it has an open row.
//! Removing a statement closes its open rows, and adding it again opens a
//! new one, so the store's rows keep its history.
//!
//! A change that is undone within its revision leaves no trace: a row that
//! the revision added and then removed is deleted, and one that it closed
//! and then added again is opened again. A revision whose changes were all
//! undone is deleted as it commits, unless it expunged.
//!
//! A revision's origin says who made it, as a node. It has none unless its
//! transaction names one.

use super::{Row, STATEMENT_TABLES, SqliteError, SqliteTransaction, id};
use crate::clock::Clock;
use alloc::{format, string::String, sync::Arc, vec};
use rdf_model::HeapTerm;

/// The revision that a transaction makes, once it changes something.
#[derive(Debug)]
pub(crate) struct Revision {
    /// The store's clock, which stamps the revision.
    clock: Arc<Clock>,
    /// The revision's id, once it is made.
    id: Option<i64>,
    /// Who makes the revision, if the transaction has named them.
    origin: Option<HeapTerm>,
    /// How many rows the revision has added.
    added: u64,
    /// How many rows the revision has closed.
    closed: u64,
    /// Whether the revision is kept as it commits, whatever its rows: one
    /// that expunges is.
    kept: bool,
}

impl Revision {
    pub(crate) fn new(clock: Arc<Clock>) -> Self {
        Self {
            clock,
            id: None,
            origin: None,
            added: 0,
            closed: 0,
            kept: false,
        }
    }
}

/// The store's clock, resumed from its database: counting from the store's
/// epoch, and ahead of every revision already there.
pub(crate) async fn clock(conn: &libsql::Connection) -> Result<Clock, SqliteError> {
    let sql = "SELECT cast(val AS integer) FROM rdf_config WHERE key = 'epoch'";
    let mut rows = conn.query(sql, ()).await?;
    let epoch = match rows.next().await? {
        Some(row) => u64::try_from(row.get::<i64>(0)?).map_err(|_| SqliteError::InvalidEpoch)?,
        None => return Err(SqliteError::InvalidEpoch),
    };
    let mut rows = conn.query("SELECT max(time) FROM rdf_revision", ()).await?;
    let latest = match rows.next().await? {
        Some(row) => row.get::<Option<i64>>(0)?.unwrap_or(0),
        None => 0,
    };
    Ok(Clock::new(epoch, latest))
}

impl SqliteTransaction {
    /// Names the origin of this transaction's revision: who makes it, as a
    /// node, which the store interns as it does a statement's. Only a store
    /// that keeps revisions, with the `revisions` feature, has this.
    ///
    /// The origin is interned only once the transaction changes
    /// something, so a transaction that changes nothing leaves no trace of
    /// it either. Naming another origin replaces the first.
    ///
    /// # Errors
    ///
    /// Returns [`SqliteError::ReadOnly`] if the transaction was begun to
    /// read, [`SqliteError::InvalidLiteralTerm`] if the origin is a literal,
    /// and [`SqliteError::InvalidDefaultGraphTerm`] if it is the default-graph
    /// marker.
    pub async fn set_origin(&mut self, origin: impl Into<HeapTerm>) -> Result<(), SqliteError> {
        self.ensure_writable()?;
        let origin = origin.into();
        match &origin {
            HeapTerm::Iri(_) | HeapTerm::BNode(_) => {},
            HeapTerm::DefaultGraph => return Err(SqliteError::InvalidDefaultGraphTerm),
            _ => return Err(SqliteError::InvalidLiteralTerm),
        }
        if let Some(revision) = self.revision.id {
            let node = self.intern_node(&origin).await?;
            let sql = "UPDATE rdf_revision SET origin = ?1 WHERE id = ?2";
            self.tx
                .execute(sql, vec![id(node), libsql::Value::Integer(revision)])
                .await?;
        }
        self.revision.origin = Some(origin);
        Ok(())
    }

    /// Adds a statement, unless it holds already: opens its rows again if
    /// this revision closed them, and otherwise adds a row.
    pub(crate) async fn insert_row(&mut self, row: Row) -> Result<(), SqliteError> {
        let revision = match self.revision.id {
            Some(revision) => revision,
            None if self.holds(&row).await? => return Ok(()),
            None => self.new_revision().await?,
        };
        let (table, matching, r) = (row.table, row.matching(), row.revision_parameter());
        let sql = format!(
            "INSERT INTO {table} ({}, r_from) SELECT {}, {r} \
               WHERE NOT EXISTS (SELECT 1 FROM {table} WHERE {matching} AND r_to IS NULL)",
            row.columns.join(", "),
            row.parameters(),
        );
        let mut values = row.values;
        values.push(libsql::Value::Integer(revision));
        if self.revision.closed > 0 {
            let reopen = format!("UPDATE {table} SET r_to = NULL WHERE {matching} AND r_to = {r}");
            let reopened = self.tx.execute(&reopen, values.clone()).await?;
            self.revision.closed -= reopened;
            if reopened > 0 {
                return Ok(());
            }
        }
        self.revision.added += self.tx.execute(&sql, values).await?;
        Ok(())
    }

    /// Removes a statement: deletes its row if this revision added it, and
    /// otherwise closes its open rows.
    pub(crate) async fn remove_row(&mut self, row: Row) -> Result<(), SqliteError> {
        let revision = match self.revision.id {
            Some(revision) => revision,
            None if !self.holds(&row).await? => return Ok(()),
            None => self.new_revision().await?,
        };
        let (table, matching, r) = (row.table, row.matching(), row.revision_parameter());
        let mut values = row.values;
        values.push(libsql::Value::Integer(revision));
        if self.revision.added > 0 {
            let delete = format!("DELETE FROM {table} WHERE {matching} AND r_from = {r}");
            self.revision.added -= self.tx.execute(&delete, values.clone()).await?;
        }
        let close = format!("UPDATE {table} SET r_to = {r} WHERE {matching} AND r_to IS NULL");
        self.revision.closed += self.tx.execute(&close, values).await?;
        Ok(())
    }

    /// Removes every statement, as [`remove_row`](Self::remove_row)
    /// removes one.
    pub(crate) async fn clear_rows(&mut self) -> Result<(), SqliteError> {
        for table in STATEMENT_TABLES {
            let revision = match self.revision.id {
                Some(revision) => revision,
                None if !self.holds_any(table).await? => continue,
                None => self.new_revision().await?,
            };
            if self.revision.added > 0 {
                let delete = format!("DELETE FROM {table} WHERE r_from = ?1");
                self.revision.added -= self.tx.execute(&delete, [revision]).await?;
            }
            let close = format!("UPDATE {table} SET r_to = ?1 WHERE r_to IS NULL");
            self.revision.closed += self.tx.execute(&close, [revision]).await?;
        }
        Ok(())
    }

    /// Does what is left to do before the transaction commits: deletes its
    /// revision if no row refers to it, as its changes were all undone,
    /// unless the revision is to be kept.
    pub(crate) async fn finish(&mut self) -> Result<(), SqliteError> {
        if let Some(revision) = self.revision.id
            && !self.revision.kept
            && self.revision.added + self.revision.closed == 0
        {
            let sql = "DELETE FROM rdf_revision WHERE id = ?1";
            self.tx.execute(sql, [revision]).await?;
        }
        Ok(())
    }

    /// This transaction's revision, made now if the transaction has made
    /// none yet, and kept as it commits, whether or not a row refers to it.
    pub(crate) async fn kept_revision(&mut self) -> Result<i64, SqliteError> {
        let revision = match self.revision.id {
            Some(revision) => revision,
            None => self.new_revision().await?,
        };
        self.revision.kept = true;
        Ok(revision)
    }

    /// Makes this transaction's revision, stamped by the store's clock, of
    /// the origin that the transaction named, if any.
    async fn new_revision(&mut self) -> Result<i64, SqliteError> {
        let origin = match self.revision.origin.clone() {
            Some(origin) => id(self.intern_node(&origin).await?),
            None => libsql::Value::Null,
        };
        let time = libsql::Value::Integer(self.revision.clock.tick());
        let sql = "INSERT INTO rdf_revision (time, origin) VALUES (?1, ?2) RETURNING id";
        let mut rows = self.tx.query(sql, vec![time, origin]).await?;
        let row = rows.next().await?.expect("should return a row");
        let id = row.get::<i64>(0)?;
        self.revision.id = Some(id);
        Ok(id)
    }

    /// Whether a statement holds: whether its table has an open row of it.
    async fn holds(&self, row: &Row) -> Result<bool, SqliteError> {
        let sql = format!(
            "SELECT 1 FROM {} WHERE {} AND r_to IS NULL LIMIT 1",
            row.table,
            row.matching(),
        );
        let mut rows = self.tx.query(&sql, row.values.clone()).await?;
        Ok(rows.next().await?.is_some())
    }

    /// Whether any statement of a table holds.
    async fn holds_any(&self, table: &str) -> Result<bool, SqliteError> {
        let sql = format!("SELECT 1 FROM {table} WHERE r_to IS NULL LIMIT 1");
        let mut rows = self.tx.query(&sql, ()).await?;
        Ok(rows.next().await?.is_some())
    }
}

impl Row {
    /// The parameter that a revision is bound to, after the statement's
    /// values.
    fn revision_parameter(&self) -> String {
        format!("?{}", self.columns.len() + 1)
    }
}
