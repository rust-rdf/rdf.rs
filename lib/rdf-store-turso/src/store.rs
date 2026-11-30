// This is free and unencumbered software released into the public domain.

use super::{SCHEMA_SQL, SCHEMA_VERSION, SchemaVersion, TursoError, TursoTransaction, Tx};
use alloc::{string::ToString, sync::Arc};
use core::sync::atomic::AtomicBool;
use rdf_store::Store;
use turso::{Builder, Connection, Database};

/// A Turso-backed quad store: it holds statements in the default
/// graph and in named graphs, named by IRIs or blank nodes. The
/// default-graph marker is accepted as an alias for a quad's `None`
/// context; the `urn:rdf:default-graph` IRI names a graph like any other.
#[allow(unused)]
#[derive(Debug)]
pub struct TursoStore {
    pub version: u32,
    pub(crate) db: Database,
    pub(crate) conn: Connection,
    /// Whether a transaction was dropped before it was finished, and is to
    /// be rolled back before the next one begins.
    pub(crate) dropped: Arc<AtomicBool>,
}

impl TursoStore {
    pub async fn new() -> Result<Self, TursoError> {
        Self::open(":memory:").await
    }

    pub async fn open(path: impl AsRef<str>) -> Result<Self, TursoError> {
        let db = Builder::new_local(path.as_ref())
            .experimental_without_rowid(true)
            .build()
            .await?;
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
    pub async fn with_database(db: Database) -> Result<Self, TursoError> {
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
        Ok(Self {
            version,
            db,
            conn,
            dropped: Arc::new(AtomicBool::new(false)),
        })
    }
}

/// # Cancel safety
///
/// - `read` / `write` (begin): these begin a transaction on the store's
///   connection and return a `TursoTransaction` that holds it. The store has
///   one connection, so one transaction at a time: beginning another while
///   one is unfinished fails. A transaction that is dropped unfinished, as a
///   read transaction usually is, is rolled back when the next one begins.
/// - Mutating methods (`insert`, `remove`, etc.): use the transaction handle
///   and execute SQL statements via the `turso` transaction API. Cancelling a
///   single statement's future will not automatically roll back the whole
///   transaction — the caller must explicitly call `rollback` or drop the
///   transaction without committing.
/// - `commit` / `rollback`: these call the underlying `tx.commit()` /
///   `tx.rollback()` async APIs. These operations rely on the database driver's
///   semantics — cancellation while a commit is in-flight can leave the client
///   unsure whether the commit succeeded. Callers must drive `commit` to
///   completion if they require determinism.
impl Store for TursoStore {
    type Error = TursoError;
    type Read = TursoTransaction;
    type Write = TursoTransaction;

    async fn read(&mut self) -> Result<Self::Read, Self::Error> {
        let tx = Tx::begin(&self.conn, &self.dropped).await?;
        Ok(TursoTransaction { tx })
    }

    async fn write(&mut self) -> Result<Self::Write, Self::Error> {
        let tx = Tx::begin(&self.conn, &self.dropped).await?;
        Ok(TursoTransaction { tx })
    }
}
