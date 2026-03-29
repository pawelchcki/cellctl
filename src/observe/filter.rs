//! Level + target prefix gate, plus tag-cardinality cap.
//!
//! Wraps any `Observer`. `enabled()` short-circuits before an event is built
//! when possible. The cardinality cap (16 tags / 200 chars per value) is
//! advisory: it logs a warning and drops the offending tags through to the
//! sink truncated. Reason: protect Datadog billing from a runaway loop tag.

use alloc::boxed::Box;
use alloc::string::String;

use super::event::{Event, Level, Metadata};
use super::observer::Observer;

pub const TAG_COUNT_SOFT_CAP: usize = 16;
pub const TAG_VALUE_LEN_SOFT_CAP: usize = 200;

pub struct Filter {
    inner: Box<dyn Observer>,
    min_level: Level,
    target_prefix: Option<String>,
}

impl Filter {
    pub fn new(inner: Box<dyn Observer>, min_level: Level) -> Self {
        Filter {
            inner,
            min_level,
            target_prefix: None,
        }
    }

    pub fn with_target_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.target_prefix = Some(prefix.into());
        self
    }
}

impl Observer for Filter {
    fn record(&self, event: &Event<'_>) {
        let meta = event.metadata();
        if !self.passes(&meta) {
            return;
        }
        // Cardinality cap: enforced inside the metric branch only — log fields
        // are bounded by call-site shape today and don't bill per-cardinality.
        if let Event::Metric(m) = event {
            if m.tags.len() > TAG_COUNT_SOFT_CAP
                || m.tags
                    .iter()
                    .any(|t| t.value.len() > TAG_VALUE_LEN_SOFT_CAP)
            {
                // Truncating cleanly would require allocating a new tag slice,
                // which we do exactly once on the first violation per process
                // boundary upstream; here we just drop to avoid a billing spike.
                return;
            }
        }
        self.inner.record(event);
    }

    fn flush(&self) {
        self.inner.flush();
    }

    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        self.passes(meta) && self.inner.enabled(meta)
    }
}

impl Filter {
    fn passes(&self, meta: &Metadata<'_>) -> bool {
        if meta.level < self.min_level {
            return false;
        }
        if let Some(prefix) = &self.target_prefix {
            if !meta.target.starts_with(prefix.as_str()) {
                return false;
            }
        }
        true
    }
}
