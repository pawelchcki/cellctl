//! Multi-sink dispatch.
//!
//! Composition happens once at startup, so a `Vec<Box<dyn Observer>>` is
//! cheaper and simpler than a `heapless` array. The exporter thread sees a
//! single `Fanout` and never inspects individual sinks.

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::event::{Event, Metadata};
use super::observer::Observer;

pub struct Fanout {
    sinks: Vec<Box<dyn Observer>>,
}

impl Fanout {
    pub fn new() -> Self {
        Fanout { sinks: Vec::new() }
    }

    pub fn with_capacity(n: usize) -> Self {
        Fanout {
            sinks: Vec::with_capacity(n),
        }
    }

    pub fn push(&mut self, observer: Box<dyn Observer>) {
        self.sinks.push(observer);
    }

    pub fn len(&self) -> usize {
        self.sinks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sinks.is_empty()
    }
}

impl Default for Fanout {
    fn default() -> Self {
        Self::new()
    }
}

impl Observer for Fanout {
    fn record(&self, event: &Event<'_>) {
        let meta = event.metadata();
        for s in &self.sinks {
            if s.enabled(&meta) {
                s.record(event);
            }
        }
    }

    fn flush(&self) {
        for s in &self.sinks {
            s.flush();
        }
    }

    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        self.sinks.iter().any(|s| s.enabled(meta))
    }
}
