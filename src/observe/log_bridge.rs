//! `log` crate -> `Observer` adapter.
//!
//! Captures `log!()`/`info!()`/etc. from any third-party dep that emits
//! through the `log` facade and forwards them as `LogEvent`s. The `log`
//! facade is tiny enough to always compile in.

use alloc::borrow::Cow;
use alloc::format;

use log::{Log, Metadata as LogMetadata, Record};

use super::event::{Event, Level, LogEvent};

pub struct LogBridge;

fn convert_level(l: log::Level) -> Level {
    match l {
        log::Level::Error => Level::Error,
        log::Level::Warn => Level::Warn,
        log::Level::Info => Level::Info,
        log::Level::Debug => Level::Debug,
        log::Level::Trace => Level::Trace,
    }
}

impl Log for LogBridge {
    fn enabled(&self, _meta: &LogMetadata) -> bool {
        true
    }

    fn log(&self, record: &Record<'_>) {
        let msg = format!("{}", record.args());
        let ev = Event::Log(LogEvent {
            level: convert_level(record.level()),
            target: record.target(),
            message: Cow::Owned(msg),
            fields: &[],
            ts_ns: super::now_ns(),
        });
        super::record(&ev);
    }

    fn flush(&self) {
        super::flush();
    }
}

/// Install the global `log` facade. Idempotent: subsequent calls return
/// `Err` from `log::set_logger`, which we swallow.
pub fn install() {
    static BRIDGE: LogBridge = LogBridge;
    let _ = log::set_logger(&BRIDGE);
    log::set_max_level(log::LevelFilter::Trace);
}
