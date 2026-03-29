//! Non-blocking SPSC handoff between the AT engine and the exporter thread.
//!
//! The engine calls `record()` on the queue observer; the queue converts the
//! borrowed event into an `OwnedEvent` and pushes it onto a fixed-capacity
//! ring. When full, the oldest entry is dropped and a counter increments —
//! preserving the invariant that the AT request/response loop never blocks
//! on a wedged network sink.
//!
//! Implementation note: `heapless::spsc::Queue` requires a const generic
//! capacity. We pick a capacity at compile time (`OBSERVE_QUEUE_CAP`) and let
//! the `--observe-queue-cap` flag select a build-time-bounded subset. A truly
//! dynamic capacity would need a different ring; the trade-off isn't worth
//! it for a single embedded binary.

use core::sync::atomic::{AtomicU64, Ordering};

use alloc::boxed::Box;
use alloc::sync::Arc;

use spin::Mutex;

use super::event::Event;
use super::observer::Observer;
use super::owned::OwnedEvent;

/// Compile-time queue capacity. ~4096 owned events is roughly 1–2 MiB of heap;
/// fits comfortably in the OpenWrt budget.
pub const OBSERVE_QUEUE_CAP: usize = 4096;

/// A simple Mutex-protected ring buffer. We could use `heapless::spsc::Queue`
/// for lock-free SPSC, but the engine produces and the exporter consumes from
/// different threads and the contention is rare (one push per AT command).
/// A spin-mutex here keeps the no_std story trivial and avoids the ring's
/// const-generic ergonomics in the public API.
struct Ring {
    buf: alloc::collections::VecDeque<OwnedEvent>,
    cap: usize,
}

impl Ring {
    fn new(cap: usize) -> Self {
        Ring {
            buf: alloc::collections::VecDeque::with_capacity(cap),
            cap,
        }
    }

    fn push(&mut self, ev: OwnedEvent) -> Option<OwnedEvent> {
        let dropped = if self.buf.len() == self.cap {
            self.buf.pop_front()
        } else {
            None
        };
        self.buf.push_back(ev);
        dropped
    }

    fn pop(&mut self) -> Option<OwnedEvent> {
        self.buf.pop_front()
    }
}

pub struct QueueObserver {
    ring: Arc<Mutex<Ring>>,
    dropped: Arc<AtomicU64>,
}

impl QueueObserver {
    pub fn new(cap: usize) -> Self {
        QueueObserver {
            ring: Arc::new(Mutex::new(Ring::new(cap))),
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Returns a consumer handle for the exporter thread.
    pub fn consumer(&self) -> QueueConsumer {
        QueueConsumer {
            ring: self.ring.clone(),
            dropped: self.dropped.clone(),
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl Observer for QueueObserver {
    fn record(&self, event: &Event<'_>) {
        // The conversion happens on the producer side so the exporter thread
        // can dequeue and dispatch without ever touching the caller's stack.
        let owned = OwnedEvent::from_borrowed(event);
        let mut g = self.ring.lock();
        if g.push(owned).is_some() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct QueueConsumer {
    ring: Arc<Mutex<Ring>>,
    dropped: Arc<AtomicU64>,
}

impl QueueConsumer {
    pub fn try_pop(&self) -> Option<OwnedEvent> {
        self.ring.lock().pop()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Public re-export so callers can pass a boxed observer up to `Fanout`/
/// `set_global` without naming `Box<dyn Observer>` themselves.
pub fn boxed(cap: usize) -> Box<QueueObserver> {
    Box::new(QueueObserver::new(cap))
}
