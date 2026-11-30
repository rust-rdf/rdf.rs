// This is free and unencumbered software released into the public domain.

use thiserror::Error;

/// An error when interacting with a SQLite store.
#[derive(Debug, Error)]
pub enum SqliteError {
    /// The singleton was used as an RDF node rather than a graph selector.
    #[error("the default-graph marker is only valid in the graph slot")]
    InvalidDefaultGraphTerm,

    /// A literal was given as a statement's subject, predicate, or graph
    /// name.
    #[error("a literal is only valid in the object slot")]
    InvalidLiteralTerm,

    /// A statement's predicate was not an IRI.
    #[error("a predicate must be an IRI")]
    InvalidPredicateTerm,

    /// The store holds an RDF 1.2 triple term, which this version cannot read.
    #[error("SQLite storage of triple terms is not implemented")]
    UnsupportedTripleTerm,

    /// The store holds a node of a kind that this version does not know.
    #[error("unknown node kind in the store: {0}")]
    UnknownNodeKind(i64),

    /// The store holds a number that cannot be a value of its datatype.
    #[error("invalid number in the store")]
    InvalidNumber,

    /// The store holds a base direction that this version does not know.
    #[error("unknown base direction in the store: {0}")]
    UnknownBaseDirection(i64),

    #[error("read-only transaction")]
    ReadOnly,

    #[error("server returned: {0}")]
    Server(#[from] libsql::Error),

    #[error("other error")]
    Other,
}
