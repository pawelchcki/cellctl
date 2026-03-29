//! The trait every sink implements.
//!
//! Observers are `Send + Sync` so the global accessor can hand out a single
//! `&'static dyn Observer` to every thread (engine + exporter).

use super::event::{Event, Metadata};

pub trait Observer: Send + Sync {
    fn record(&self, event: &Event<'_>);

    fn flush(&self) {}

    fn enabled(&self, _meta: &Metadata<'_>) -> bool {
        true
    }
}

/// No-op observer used as the global default before `set_global` runs and as
/// a safe fallback inside `Filter::with_inactive`.
pub struct NopObserver;

impl Observer for NopObserver {
    fn record(&self, _event: &Event<'_>) {}
    fn enabled(&self, _meta: &Metadata<'_>) -> bool {
        false
    }
}
