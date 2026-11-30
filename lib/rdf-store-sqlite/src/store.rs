// This is free and unencumbered software released into the public domain.

use super::{SCHEMA_SQL, SCHEMA_VERSION, SchemaVersion, SqliteError, SqliteTransaction};
use alloc::{boxed::Box, string::ToString};
use libsql::{Builder, Connection, Database, TransactionBehavior};
use rdf_store::Store;

/// A SQLite-backed store, through libsql, currently limited to the default
/// graph.
/// Named-graph insertion returns [`SqliteError::UnsupportedNamedGraph`] rather
/// than discarding the graph name. The default-graph singleton is accepted as
/// an alias for a quad's `None` context.
#[allow(unused)]
#[derive(Debug)]
pub struct SqliteStore {
    pub version: u32,
    pub(crate) db: Database,
    pub(crate) conn: Connection,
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
    /// written.
    pub async fn with_database(db: Database) -> Result<Self, SqliteError> {
        let conn = db.connect()?;
        // As the Turso adapter does, enforce no foreign keys: the schema
        // gives a literal without a datatype the datatype node 0, which no
        // node has. libsql enforces foreign keys unless told not to.
        conn.execute("PRAGMA foreign_keys = OFF", ()).await?;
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
        Ok(Self { version, db, conn })
    }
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
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .await?;
        Ok(SqliteTransaction { tx })
    }

    async fn write(&mut self) -> Result<Self::Write, Self::Error> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .await?;
        Ok(SqliteTransaction { tx })
    }
}
