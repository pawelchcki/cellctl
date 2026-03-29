//! Owning variants of the event types.
//!
//! Produced exactly once: when a borrowed `Event<'_>` crosses the SPSC queue
//! to the exporter thread. Everything inside is heap-allocated through
//! `alloc::string::String` / `alloc::vec::Vec` so the exporter can take its
//! time without retaining the caller's stack frame.

use alloc::string::String;
use alloc::vec::Vec;

use super::event::{
    Event, Field, FieldValue, Level, LogEvent, MetricEvent, MetricKind, MetricValue, SpanEvent,
    SpanId, Tag, Unit,
};

#[derive(Debug, Clone)]
pub struct OwnedField {
    pub key: String,
    pub value: OwnedFieldValue,
}

#[derive(Debug, Clone)]
pub enum OwnedFieldValue {
    Str(String),
    I64(i64),
    U64(u64),
    F64(f64),
    Bool(bool),
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct OwnedTag {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct OwnedLogEvent {
    pub level: Level,
    pub target: String,
    pub message: String,
    pub fields: Vec<OwnedField>,
    pub ts_ns: u64,
}

#[derive(Debug, Clone)]
pub struct OwnedMetricEvent {
    pub name: String,
    pub kind: MetricKind,
    pub value: MetricValue,
    pub unit: Unit,
    pub tags: Vec<OwnedTag>,
    pub ts_ns: u64,
}

#[derive(Debug, Clone)]
pub struct OwnedSpanEvent {
    pub id: SpanId,
    pub name: String,
    pub fields: Vec<OwnedField>,
    pub ts_ns: u64,
}

#[derive(Debug, Clone)]
pub enum OwnedEvent {
    Log(OwnedLogEvent),
    Metric(OwnedMetricEvent),
    SpanStart(OwnedSpanEvent),
    SpanEnd { id: SpanId, ts_ns: u64 },
}

impl OwnedField {
    fn from_borrowed(f: &Field<'_>) -> Self {
        OwnedField {
            key: f.key.into(),
            value: match &f.value {
                FieldValue::Str(s) => OwnedFieldValue::Str((*s).into()),
                FieldValue::I64(v) => OwnedFieldValue::I64(*v),
                FieldValue::U64(v) => OwnedFieldValue::U64(*v),
                FieldValue::F64(v) => OwnedFieldValue::F64(*v),
                FieldValue::Bool(v) => OwnedFieldValue::Bool(*v),
                FieldValue::Bytes(b) => OwnedFieldValue::Bytes((*b).into()),
            },
        }
    }
}

impl OwnedTag {
    fn from_borrowed(t: &Tag<'_>) -> Self {
        OwnedTag {
            key: t.key.into(),
            value: t.value.as_ref().into(),
        }
    }
}

impl OwnedMetricEvent {
    pub fn from_borrowed(m: &MetricEvent<'_>) -> Self {
        OwnedMetricEvent {
            name: m.name.into(),
            kind: m.kind,
            value: m.value,
            unit: m.unit,
            tags: m.tags.iter().map(OwnedTag::from_borrowed).collect(),
            ts_ns: m.ts_ns,
        }
    }
}

impl OwnedEvent {
    pub fn from_borrowed(ev: &Event<'_>) -> Self {
        match ev {
            Event::Log(LogEvent {
                level,
                target,
                message,
                fields,
                ts_ns,
            }) => OwnedEvent::Log(OwnedLogEvent {
                level: *level,
                target: (*target).into(),
                message: message.as_ref().into(),
                fields: fields.iter().map(OwnedField::from_borrowed).collect(),
                ts_ns: *ts_ns,
            }),
            Event::Metric(m) => OwnedEvent::Metric(OwnedMetricEvent::from_borrowed(m)),
            Event::SpanStart(SpanEvent {
                id,
                name,
                fields,
                ts_ns,
            }) => OwnedEvent::SpanStart(OwnedSpanEvent {
                id: *id,
                name: (*name).into(),
                fields: fields.iter().map(OwnedField::from_borrowed).collect(),
                ts_ns: *ts_ns,
            }),
            Event::SpanEnd { id, ts_ns } => OwnedEvent::SpanEnd {
                id: *id,
                ts_ns: *ts_ns,
            },
        }
    }
}
