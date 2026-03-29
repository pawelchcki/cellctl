//! Exporter pump: drains the SPSC queue and dispatches owned events to the
//! configured `Fanout`. Runs on a dedicated OS thread so that wedged
//! network sinks can't stall the AT engine.
//!
//! The pump itself uses borrowed `Event<'_>` views over the owned data so
//! sinks never see `OwnedEvent` directly — the trait surface stays uniform.

use alloc::borrow::Cow;
use alloc::boxed::Box;

use crate::observe::event::{Event, Field, FieldValue, LogEvent, MetricEvent, SpanEvent, Tag};
use crate::observe::observer::Observer;
use crate::observe::owned::{OwnedEvent, OwnedFieldValue};
use crate::observe::queue::QueueConsumer;

pub struct Exporter {
    consumer: QueueConsumer,
    inner: Box<dyn Observer>,
}

impl Exporter {
    pub fn new(consumer: QueueConsumer, inner: Box<dyn Observer>) -> Self {
        Exporter { consumer, inner }
    }

    /// Single drain pass. Real impl runs this in a loop with a short sleep
    /// when empty; we expose it as a single fn so tests can step it.
    pub fn drain_once(&self) -> usize {
        let mut n = 0;
        while let Some(ev) = self.consumer.try_pop() {
            self.dispatch(&ev);
            n += 1;
        }
        n
    }

    fn dispatch(&self, owned: &OwnedEvent) {
        match owned {
            OwnedEvent::Log(l) => {
                let fields = build_borrowed_fields(&l.fields);
                let ev = Event::Log(LogEvent {
                    level: l.level,
                    target: l.target.as_str(),
                    message: Cow::Borrowed(l.message.as_str()),
                    fields: &fields,
                    ts_ns: l.ts_ns,
                });
                self.inner.record(&ev);
            }
            OwnedEvent::Metric(m) => {
                let tags = build_borrowed_tags(&m.tags);
                let ev = Event::Metric(MetricEvent {
                    name: m.name.as_str(),
                    kind: m.kind,
                    value: m.value,
                    unit: m.unit,
                    tags: &tags,
                    ts_ns: m.ts_ns,
                });
                self.inner.record(&ev);
            }
            OwnedEvent::SpanStart(s) => {
                let fields = build_borrowed_fields(&s.fields);
                let ev = Event::SpanStart(SpanEvent {
                    id: s.id,
                    name: s.name.as_str(),
                    fields: &fields,
                    ts_ns: s.ts_ns,
                });
                self.inner.record(&ev);
            }
            OwnedEvent::SpanEnd { id, ts_ns } => {
                let ev = Event::SpanEnd {
                    id: *id,
                    ts_ns: *ts_ns,
                };
                self.inner.record(&ev);
            }
        }
    }
}

fn build_borrowed_fields(
    owned: &[crate::observe::owned::OwnedField],
) -> alloc::vec::Vec<Field<'_>> {
    owned
        .iter()
        .map(|f| Field {
            key: f.key.as_str(),
            value: match &f.value {
                OwnedFieldValue::Str(s) => FieldValue::Str(s.as_str()),
                OwnedFieldValue::I64(v) => FieldValue::I64(*v),
                OwnedFieldValue::U64(v) => FieldValue::U64(*v),
                OwnedFieldValue::F64(v) => FieldValue::F64(*v),
                OwnedFieldValue::Bool(v) => FieldValue::Bool(*v),
                OwnedFieldValue::Bytes(b) => FieldValue::Bytes(b.as_slice()),
            },
        })
        .collect()
}

fn build_borrowed_tags(owned: &[crate::observe::owned::OwnedTag]) -> alloc::vec::Vec<Tag<'_>> {
    owned
        .iter()
        .map(|t| Tag::borrowed(t.key.as_str(), t.value.as_str()))
        .collect()
}
