//! # ⚠ EXPERIMENTAL — UNFINISHED
//!
//! The `cellctl operator` subcommand. Everything here talks to carrier
//! self-care APIs that are **reverse-engineered, undocumented, and not ours**
//! — endpoints, cookie shapes, and token lifetimes change without notice and
//! there is no contract to hold anyone to. Treat a working run as a lucky
//! snapshot, not a supported feature.
//!
//! See `experimental/README.md` for the full caveat list.
//!
//! Ships inside the `cellctl` binary behind the off-by-default `cli-operator`
//! feature. The caller injects the HTTP client (see [`dispatch`]) so this
//! crate stays independent of `cellctl`'s telemetry/transport layer.

#![no_std]

extern crate alloc;

mod cli;
mod script;

pub use cli::{dispatch, usage, Args, OperatorError};
