#![no_std]
#![cfg_attr(not(test), no_main)]
#![cfg_attr(test, feature(macro_metavar_expr_concat))]
#![allow(clippy::module_inception)]

extern crate alloc;

pub mod allocator;

#[macro_use]
pub mod observe;

pub mod at;
pub mod cli;
pub mod collector;
pub mod dump_writer;
pub mod engine;
pub mod modems;
pub mod platform;
pub mod sms;
pub mod telemetry;
pub mod topology;
pub mod ubus_methods;
