// This is free and unencumbered software released into the public domain.

//! A SQLite storage adapter for RDF.rs, a Rust framework for RDF
//! knowledge graphs.
//!
//! # Examples
//!
//! ```rust
//! use rdf_store_sqlite::{SqliteStore, SqliteTransaction};
//! ```

//!
//! # Features
//!
//! The storage API and driver require `std`. `alloc` alone does not enable the
//! driver or expose a storage implementation.
//!
//! With `revisions`, the store keeps revisions: the history of its
//! statements, as the [`SqliteStore`] documentation describes. Its schema
//! is extended for them, so a database made with the feature opens only in
//! a build with it, and one made without it only in a build without it.

#![no_std]
#![cfg(feature = "std")]
#![deny(unsafe_code)]
#![allow(unused_imports)]
#![cfg_attr(docsrs, feature(doc_cfg))]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

pub use rdf_store::{ReadTransaction, Store, StoreOptions, WriteTransaction};

#[cfg(feature = "revisions")]
mod clock;

mod error;
pub use error::*;

#[cfg(feature = "revisions")]
mod expunge;
#[cfg(feature = "revisions")]
pub use expunge::*;

mod number;

#[cfg(feature = "revisions")]
mod revision;

mod schema;
pub use schema::*;

mod store;
pub use store::*;

mod transaction;
pub use transaction::*;

#[doc = include_str!("../README.md")]
#[cfg(doctest)]
pub struct ReadmeDoctests;
