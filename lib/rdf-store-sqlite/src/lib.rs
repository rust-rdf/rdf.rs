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

#![no_std]
#![cfg(feature = "std")]
#![deny(unsafe_code)]
#![allow(unused_imports)]
#![cfg_attr(docsrs, feature(doc_cfg))]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

pub use rdf_store::{ReadTransaction, Store, StoreOptions, WriteTransaction};

mod error;
pub use error::*;

mod number;

mod schema;
pub use schema::*;

mod store;
pub use store::*;

mod transaction;
pub use transaction::*;

#[doc = include_str!("../README.md")]
#[cfg(doctest)]
pub struct ReadmeDoctests;
