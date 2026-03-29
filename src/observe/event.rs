//! Borrowed-on-the-hot-path event types.
//!
//! These structures carry references where possible so that synchronous
//! `record()` from the AT engine costs nothing more than a few pointer copies.
//! When an event needs to cross a thread boundary (queue handoff to the
//! exporter thread) it is converted into the owning variants in `owned.rs`.

use alloc::borrow::Cow;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Level {
    Trace = 0,
    Debug = 1,
    Info = 2,
    Warn = 3,
    Error = 4,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetricKind {
    Counter,
    Gauge,
    Histogram,
    Distribution,
}

impl MetricKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MetricKind::Counter => "counter",
            MetricKind::Gauge => "gauge",
            MetricKind::Histogram => "histogram",
            MetricKind::Distribution => "distribution",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MetricValue {
    I64(i64),
    F64(f64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
    None,
    Count,
    Bytes,
    Seconds,
    Milliseconds,
    Dbm,
    Db,
    Percent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct SpanId(pub u64);

pub struct Field<'a> {
    pub key: &'a str,
    pub value: FieldValue<'a>,
}

pub enum FieldValue<'a> {
    Str(&'a str),
    I64(i64),
    U64(u64),
    F64(f64),
    Bool(bool),
    Bytes(&'a [u8]),
}

pub struct Tag<'a> {
    pub key: &'a str,
    /// `Cow` lets call sites pass `&str` or `String` (via `.into()`).
    pub value: Cow<'a, str>,
}

impl<'a> Tag<'a> {
    pub const fn borrowed(key: &'a str, value: &'a str) -> Self {
        Self {
            key,
            value: Cow::Borrowed(value),
        }
    }
}

/// Lightweight metadata used by `Observer::enabled` to gate work without
/// constructing a full event. Filters short-circuit on this.
pub struct Metadata<'a> {
    pub level: Level,
    pub target: &'a str,
}

pub struct LogEvent<'a> {
    pub level: Level,
    pub target: &'a str,
    pub message: Cow<'a, str>,
    pub fields: &'a [Field<'a>],
    pub ts_ns: u64,
}

pub struct MetricEvent<'a> {
    pub name: &'a str,
    pub kind: MetricKind,
    pub value: MetricValue,
    pub unit: Unit,
    pub tags: &'a [Tag<'a>],
    pub ts_ns: u64,
}

pub struct SpanEvent<'a> {
    pub id: SpanId,
    pub name: &'a str,
    pub fields: &'a [Field<'a>],
    pub ts_ns: u64,
}

pub enum Event<'a> {
    Log(LogEvent<'a>),
    Metric(MetricEvent<'a>),
    SpanStart(SpanEvent<'a>),
    SpanEnd { id: SpanId, ts_ns: u64 },
}

impl<'a> Event<'a> {
    pub fn metadata(&self) -> Metadata<'_> {
        match self {
            Event::Log(l) => Metadata {
                level: l.level,
                target: l.target,
            },
            Event::Metric(m) => Metadata {
                level: Level::Info,
                target: m.name,
            },
            Event::SpanStart(s) => Metadata {
                level: Level::Debug,
                target: s.name,
            },
            Event::SpanEnd { .. } => Metadata {
                level: Level::Debug,
                target: "span.end",
            },
        }
    }
}
