// This is free and unencumbered software released into the public domain.

use thiserror::Error;

/// An error when interacting with a SQLite store.
#[derive(Debug, Error)]
pub enum SqliteError {
    /// This backend currently stores statements only in the default graph.
    #[error("SQLite named-graph storage is not implemented")]
    UnsupportedNamedGraph,

    /// The singleton was used as an RDF node rather than a graph selector.
    #[error("the default-graph marker is only valid in the graph slot")]
    InvalidDefaultGraphTerm,

    /// A literal was given as a statement's subject or predicate.
    #[error("a literal is only valid in the object slot")]
    InvalidLiteralTerm,

    /// A statement's predicate was not an IRI.
    #[error("a predicate must be an IRI")]
    InvalidPredicateTerm,

    /// The store holds a node of a kind that this version does not know.
    #[error("unknown node kind in the store: {0}")]
    UnknownNodeKind(i64),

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
