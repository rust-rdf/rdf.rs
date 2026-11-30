// This is free and unencumbered software released into the public domain.

use super::{
    SCHEMA_SQL, SCHEMA_VERSION, SchemaVersion, SqliteError, SqliteTransaction, query_only,
};
#[cfg(feature = "revisions")]
use crate::{clock::Clock, revision};
#[cfg(feature = "revisions")]
use alloc::sync::Arc;
use alloc::{boxed::Box, string::ToString};
use libsql::{Builder, Connection, Database, TransactionBehavior};
use rdf_store::Store;

/// A SQLite-backed quad store, through libsql: it holds statements in the default
/// graph and in named graphs, named by IRIs or blank nodes. The
/// default-graph marker is accepted as an alias for a quad's `None`
/// context; the `urn:rdf:default-graph` IRI names a graph like any other.
///
/// # Revisions
///
/// With the `revisions` feature, the store keeps revisions. A write
/// transaction that changes something is a revision, stamped with a time
/// by the store's hybrid logical clock: the milliseconds since the store's
/// epoch, 2026-01-01, in its high bits and a counter in its low 16 bits,
/// so that times never repeat or go back. A statement's rows name the
/// revision that added it and the one that removed it, if any: a removed
/// statement's row is kept, so the store holds its history, and reads see
/// only the statements that hold. A revision may also have an origin, who
/// made it, which its transaction names with `set_origin`. A removed
/// statement's rows go for good only once a transaction expunges them,
/// with `expunge`.
#[allow(unused)]
#[derive(Debug)]
pub struct SqliteStore {
    pub version: u32,
    pub(crate) db: Database,
    pub(crate) conn: Connection,
    /// The store's clock, which stamps its revisions.
    #[cfg(feature = "revisions")]
    pub(crate) clock: Arc<Clock>,
}

impl SqliteStore {
    pub async fn new() -> Result<Self, SqliteError> {
        Self::open(":memory:").await
    }

    pub async fn open(path: impl AsRef<str>) -> Result<Self, SqliteError> {
        let db = Builder::new_local(path.as_ref()).build().await?;
        Self::with_database(db).await
    }

    /// Opens a store in a database that is already open: one that the
    /// application has built with options of its own, such as encryption,
    /// or keeps other data in. The store makes its tables in it, all named
    /// `rdf_*`, unless they are there already, and touches no others.
    ///
    /// # Errors
    ///
    /// Returns an error if the database cannot be connected to, read, or
    /// written. A store that keeps revisions is refused without the
    /// `revisions` feature, with [`SqliteError::StoreWithRevisions`], and
    /// one that keeps none is refused with it, with
    /// [`SqliteError::StoreWithoutRevisions`].
    pub async fn with_database(db: Database) -> Result<Self, SqliteError> {
        let conn = db.connect()?;
        // Every row refers only to nodes that are there, a literal's
        // datatype included.
        conn.execute("PRAGMA foreign_keys = ON", ()).await?;
        let version: SchemaVersion = match conn
            .query(
                "SELECT cast(c.val as integer) FROM rdf_config c WHERE c.key = 'schema' LIMIT 1",
                (),
            )
            .await
        {
            Err(err) => {
                if err.to_string().contains("no such table: rdf_config") {
                    conn.execute_batch(SCHEMA_SQL).await?;
                    SCHEMA_VERSION
                } else {
                    return Err(err.into());
                }
            },
            Ok(mut rows) => {
                if let Some(row) = rows.next().await? {
                    row.get::<SchemaVersion>(0)?
                } else {
                    // TODO: migrate the schema to the latest version
                    SCHEMA_VERSION
                }
            },
        };
        // A store keeps revisions or not as it was made, and opens only in
        // a build that does the same.
        let revisions = keeps_revisions(&conn).await?;
        #[cfg(not(feature = "revisions"))]
        if revisions {
            return Err(SqliteError::StoreWithRevisions);
        }
        #[cfg(feature = "revisions")]
        if !revisions {
            return Err(SqliteError::StoreWithoutRevisions);
        }
        #[cfg(feature = "revisions")]
        let clock = Arc::new(revision::clock(&conn).await?);
        Ok(Self {
            version,
            db,
            conn,
            #[cfg(feature = "revisions")]
            clock,
        })
    }

    /// Begins a transaction of this store's, on a transaction of its
    /// connection, to write or only to read. Once it has begun, its
    /// connection may change the database only if it is to write, as
    /// [`query_only`] says; should that fail, the transaction is rolled back
    /// as it is dropped.
    async fn transaction(&self, writable: bool) -> Result<SqliteTransaction, SqliteError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .await?;
        tx.execute(query_only(writable), ()).await?;
        Ok(SqliteTransaction {
            tx,
            writable,
            #[cfg(feature = "revisions")]
            revision: revision::Revision::new(self.clock.clone()),
        })
    }
}

/// Whether a database's store keeps revisions, as its configuration says.
async fn keeps_revisions(conn: &Connection) -> Result<bool, SqliteError> {
    let sql = "SELECT 1 FROM rdf_config WHERE key = 'revisions'";
    let mut rows = conn.query(sql, ()).await?;
    Ok(rows.next().await?.is_some())
}

/// # Cancel safety
///
/// - `read` / `write` (begin): these begin a transaction on the store's
///   connection and return a `SqliteTransaction` that holds it. The store has
///   one connection, so one transaction at a time: beginning another while
///   one is unfinished fails. A transaction that is dropped unfinished, as a
///   read transaction usually is, is rolled back as it is dropped.
/// - Mutating methods (`insert`, `remove`, etc.): use the transaction handle
///   and execute SQL statements via the `libsql` transaction API. Cancelling a
///   single statement's future will not automatically roll back the whole
///   transaction — the caller must explicitly call `rollback` or drop the
///   transaction without committing.
/// - `commit` / `rollback`: these call the underlying `tx.commit()` /
///   `tx.rollback()` async APIs. These operations rely on the database driver's
///   semantics — cancellation while a commit is in-flight can leave the client
///   unsure whether the commit succeeded. Callers must drive `commit` to
///   completion if they require determinism.
impl Store for SqliteStore {
    type Error = SqliteError;
    type Read = SqliteTransaction;
    type Write = SqliteTransaction;

    async fn read(&mut self) -> Result<Self::Read, Self::Error> {
        self.transaction(false).await
    }

    async fn write(&mut self) -> Result<Self::Write, Self::Error> {
        self.transaction(true).await
    }
}
