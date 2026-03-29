//! The observability abstraction layer.
//!
//! Engine, parser, command, and platform code emit events through this module
//! only. Sinks (StatsD, Datadog, OTLP, syslog) are plugged in at startup
//! through `set_global` and never named at the call site. See the addendum
//! plan for the full rationale.
//!
//! Layout:
//! - [`event`] — borrowed-on-the-hot-path event types (`Event`, `LogEvent`,
//!   `MetricEvent`, etc.).
//! - [`owned`] — owning variants used when an event crosses the queue
//!   boundary into the exporter thread.
//! - [`observer`] — the `Observer` trait implemented by every sink.
//! - [`fanout`] — multi-sink dispatch (composed once at startup).
//! - [`filter`] — level + target prefix gate plus tag cardinality cap.
//! - [`queue`] — non-blocking SPSC handoff.
//! - [`macros`] — the `log_*!` / `metric_*!` / `span!` macros.
//! - [`log_bridge`] — `log` crate compatibility shim, opted in at runtime.
//! - [`testing`] — `Recorder` for tests (cfg-gated).

pub mod event;
pub mod fanout;
pub mod filter;
pub mod log_bridge;
#[macro_use]
pub mod macros;
pub mod observer;
pub mod owned;
pub mod queue;
pub mod registry;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use crate::observe::event::{Event, FieldValue, Metadata, MetricValue, SpanId};
use crate::observe::observer::{NopObserver, Observer};

/// Global observer pointer.
///
/// Stored as `*const ()` because `AtomicPtr<dyn Observer>` is not legal
/// (DSTs can't go through `AtomicPtr`). We round-trip through `*const ()`
/// and reconstruct the trait object via `core::ptr::from_raw_parts` —
/// except that's nightly. Workaround: store a pointer to a thin wrapper
/// (`&'static dyn Observer` is also a fat pointer). Simplest correct option
/// is a pointer to a `&'static dyn Observer` *vtable holder*, i.e. a
/// `&'static GlobalSlot`. We use a static `OnceCell`-style pattern with a
/// pointer to a `dyn Observer` reference.
static GLOBAL: AtomicPtr<&'static dyn Observer> = AtomicPtr::new(core::ptr::null_mut());

/// Default observer used before `set_global` runs.
static NOP: NopObserver = NopObserver;

/// Set the global observer. Intended to be called exactly once at startup.
/// Subsequent calls overwrite — convenient for tests, harmless in production
/// because the binary only has a single `main`.
///
/// Caller is responsible for keeping the storage alive (`Box::leak` is the
/// usual pattern, see `telemetry::build_observer`).
pub fn set_global(observer: &'static dyn Observer) {
    // We need a `'static` storage slot that holds the trait object reference.
    // Box::leak gives us exactly that.
    let boxed: alloc::boxed::Box<&'static dyn Observer> = alloc::boxed::Box::new(observer);
    let raw = alloc::boxed::Box::into_raw(boxed);
    let prev = GLOBAL.swap(raw, Ordering::Release);
    if !prev.is_null() {
        // Drop the previous slot to avoid leaking on repeated `set_global`
        // calls in tests. Safe because we own all writes through this fn.
        unsafe { drop(alloc::boxed::Box::from_raw(prev)) };
    }
}

#[inline]
fn current() -> &'static dyn Observer {
    let ptr = GLOBAL.load(Ordering::Acquire);
    if ptr.is_null() {
        &NOP as &'static dyn Observer
    } else {
        // SAFETY: ptr was produced by `Box::into_raw` on a `Box<&'static dyn
        // Observer>` and is never freed except by `set_global` (which only
        // frees the *previous* slot after publishing the new one). Loads
        // race-free with respect to the swap due to Acquire/Release ordering.
        unsafe { *ptr }
    }
}

/// Synchronous record entry point used by macros and `log_bridge`.
#[inline]
pub fn record(event: &Event<'_>) {
    let obs = current();
    let meta = event.metadata();
    if obs.enabled(&meta) {
        obs.record(event);
    }
}

pub fn flush() {
    current().flush();
}

/// Build a stack-only `[Tag; 8]` from `(&str, &str)` pairs and emit a
/// counter event. Shared by every `Telemetry` adapter so the borrow
/// dance lives in one place.
#[inline]
pub fn emit_counter(name: &'static str, n: i64, tags: &[(&'static str, &str)]) {
    use crate::observe::event::{Event, MetricEvent, MetricKind, MetricValue, Tag, Unit};
    let len = tags.len().min(8);
    let tag_buf: [Tag<'_>; 8] = core::array::from_fn(|i| {
        if i < len {
            Tag::borrowed(tags[i].0, tags[i].1)
        } else {
            Tag::borrowed("", "")
        }
    });
    record(&Event::Metric(MetricEvent {
        name,
        kind: MetricKind::Counter,
        value: MetricValue::I64(n),
        unit: Unit::None,
        tags: &tag_buf[..len],
        ts_ns: now_ns(),
    }));
}

pub fn enabled(meta: &Metadata<'_>) -> bool {
    current().enabled(meta)
}

// --- Time + span id helpers used by the macros ----------------------------

/// Monotonic-ish nanosecond timestamp. Implementation is platform-dependent
/// (`platform::clock` should provide it). Returns 0 on no_std targets without
/// a wired clock so events still flow during early boot / unit tests.
#[inline]
pub fn now_ns() -> u64 {
    crate::platform::clock_now_ns()
}

static SPAN_COUNTER: AtomicU64 = AtomicU64::new(1);

#[inline]
pub fn next_span_id() -> SpanId {
    SpanId(SPAN_COUNTER.fetch_add(1, Ordering::Relaxed))
}

// --- Conversion helpers used by macros ------------------------------------

/// Implemented for the types we know how to stick into a `Field`. The macros
/// dispatch through this trait so call sites don't have to name the variant.
pub trait AsFieldValue {
    fn as_field_value(&self) -> FieldValue<'_>;
}

impl AsFieldValue for &str {
    fn as_field_value(&self) -> FieldValue<'_> {
        FieldValue::Str(self)
    }
}
impl AsFieldValue for alloc::string::String {
    fn as_field_value(&self) -> FieldValue<'_> {
        FieldValue::Str(self.as_str())
    }
}
impl AsFieldValue for i64 {
    fn as_field_value(&self) -> FieldValue<'_> {
        FieldValue::I64(*self)
    }
}
impl AsFieldValue for u64 {
    fn as_field_value(&self) -> FieldValue<'_> {
        FieldValue::U64(*self)
    }
}
impl AsFieldValue for i32 {
    fn as_field_value(&self) -> FieldValue<'_> {
        FieldValue::I64(*self as i64)
    }
}
impl AsFieldValue for u32 {
    fn as_field_value(&self) -> FieldValue<'_> {
        FieldValue::U64(*self as u64)
    }
}
impl AsFieldValue for f64 {
    fn as_field_value(&self) -> FieldValue<'_> {
        FieldValue::F64(*self)
    }
}
impl AsFieldValue for bool {
    fn as_field_value(&self) -> FieldValue<'_> {
        FieldValue::Bool(*self)
    }
}
impl AsFieldValue for &[u8] {
    fn as_field_value(&self) -> FieldValue<'_> {
        FieldValue::Bytes(self)
    }
}

pub trait IntoMetricValue {
    fn into_metric_value(self) -> MetricValue;
}

impl IntoMetricValue for i64 {
    fn into_metric_value(self) -> MetricValue {
        MetricValue::I64(self)
    }
}
impl IntoMetricValue for i32 {
    fn into_metric_value(self) -> MetricValue {
        MetricValue::I64(self as i64)
    }
}
impl IntoMetricValue for u32 {
    fn into_metric_value(self) -> MetricValue {
        MetricValue::I64(self as i64)
    }
}
impl IntoMetricValue for u64 {
    fn into_metric_value(self) -> MetricValue {
        MetricValue::I64(self as i64)
    }
}
impl IntoMetricValue for f64 {
    fn into_metric_value(self) -> MetricValue {
        MetricValue::F64(self)
    }
}
impl IntoMetricValue for f32 {
    fn into_metric_value(self) -> MetricValue {
        MetricValue::F64(self as f64)
    }
}
