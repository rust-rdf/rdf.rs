// This is free and unencumbered software released into the public domain.

pub type SchemaVersion = u32;
pub type NodeId = u64;

pub const SCHEMA_VERSION: SchemaVersion = 1;

/// The schema that the store makes its tables by.
#[cfg(not(feature = "revisions"))]
pub(crate) const SCHEMA_SQL: &str = include_str!("../etc/schema.sql");

/// The schema that the store makes its tables by: with the `revisions`
/// feature, one that keeps revisions.
#[cfg(feature = "revisions")]
pub(crate) const SCHEMA_SQL: &str = include_str!("../etc/revisions.sql");
