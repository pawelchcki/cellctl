//! Transport-agnostic client for cellular operator self-care APIs.
//!
//! Each operator module (`orange`, `play24`) exposes a `status(client, creds)`
//! function that returns the common [`types::AccountStatus`] DTO. The library
//! does no I/O of its own — callers implement [`http::HttpClient`] (sync,
//! owned bytes-in/bytes-out) and the library drives the protocol.

#![no_std]

extern crate alloc;

pub mod error;
pub mod http;
pub mod types;

#[cfg(feature = "orange")]
pub mod orange;
#[cfg(feature = "play24")]
pub mod play24;

pub use error::Error;
pub use http::{HttpClient, HttpError, HttpRequest, HttpResponse, Method};
pub use types::{AccountStatus, Bytes, Package, PlnGrosze, Seconds};
