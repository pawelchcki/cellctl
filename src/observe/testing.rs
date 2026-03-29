//! In-memory recorder used by unit and integration tests.
//!
//! Gated by `feature = "testing"` (or `cfg(test)` inside this crate). The
//! recorder owns a `Mutex<Vec<OwnedEvent>>` and exposes the captured stream
//! as a slice. Tests that need to assert specific shapes drain it after
//! exercising the engine.

#![cfg(any(test, feature = "testing"))]

use alloc::vec::Vec;

use spin::Mutex;

use super::event::Event;
use super::observer::Observer;
use super::owned::OwnedEvent;

pub struct Recorder {
    events: Mutex<Vec<OwnedEvent>>,
}

impl Recorder {
    pub const fn new() -> Self {
        Recorder {
            events: Mutex::new(Vec::new()),
        }
    }

    pub fn snapshot(&self) -> Vec<OwnedEvent> {
        self.events.lock().clone()
    }

    pub fn drain(&self) -> Vec<OwnedEvent> {
        let mut g = self.events.lock();
        core::mem::take(&mut *g)
    }

    pub fn len(&self) -> usize {
        self.events.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.lock().is_empty()
    }
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Observer for Recorder {
    fn record(&self, event: &Event<'_>) {
        self.events.lock().push(OwnedEvent::from_borrowed(event));
    }
}

/// Held by any test that calls `crate::observe::set_global` to swap in a
/// `Recorder`. Without it, tests in different modules race on the
/// process-wide observer slot.
pub static GLOBAL_OBSERVER_LOCK: Mutex<()> = Mutex::new(());
