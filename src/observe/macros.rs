//! `log_*!` / `metric_*!` / `span!` macros.
//!
//! Pure `macro_rules!` so the no_std build keeps zero proc-macro dependencies.
//! All macros desugar to an explicit `crate::observe::record(&Event::...)`
//! call so call sites stay free of trait imports.
//!
//! Usage:
//!
//! ```ignore
//! log_info!(target: "engine::session", "AT response in {}ms", elapsed_ms;
//!           port = port_str, cmd = cmd_name);
//! metric_gauge!("csq.rssi_dbm", rssi_dbm, unit = Dbm; port = port_str, operator = op);
//! ```
//!
//! Field/tag lists are optional (the `;` separator only appears when present).
//!
//! Note: these macros use `format!` to build the message. Borrowing a `&str`
//! literal is the zero-alloc fast path (`Cow::Borrowed`); anything with format
//! arguments allocates. That trade-off matches the engine's pattern of cheap
//! "got URC X" logs vs. occasional "rx response in {}ms" logs.

#[macro_export]
macro_rules! __observe_field {
    ($key:ident = $val:expr) => {
        $crate::observe::event::Field {
            key: stringify!($key),
            value: $crate::observe::AsFieldValue::as_field_value(&$val),
        }
    };
}

#[macro_export]
macro_rules! __observe_tag {
    ($key:ident = $val:expr) => {
        $crate::observe::event::Tag {
            key: stringify!($key),
            value: ::core::convert::Into::into($val),
        }
    };
}

// Two arms: with-args (allocates) and literal-only (borrowed).
#[macro_export]
macro_rules! __observe_log {
    ($level:expr, target: $target:expr, $msg:literal $(; $($k:ident = $v:expr),+ $(,)?)?) => {{
        let __fields = [ $( $( $crate::__observe_field!($k = $v) ),+ )? ];
        let __ev = $crate::observe::event::Event::Log($crate::observe::event::LogEvent {
            level: $level,
            target: $target,
            message: ::alloc::borrow::Cow::Borrowed($msg),
            fields: &__fields,
            ts_ns: $crate::observe::now_ns(),
        });
        $crate::observe::record(&__ev);
    }};
    ($level:expr, target: $target:expr, $msg:literal, $($arg:expr),+ $(; $($k:ident = $v:expr),+ $(,)?)?) => {{
        let __fields = [ $( $( $crate::__observe_field!($k = $v) ),+ )? ];
        let __msg = ::alloc::format!($msg, $($arg),+);
        let __ev = $crate::observe::event::Event::Log($crate::observe::event::LogEvent {
            level: $level,
            target: $target,
            message: ::alloc::borrow::Cow::Owned(__msg),
            fields: &__fields,
            ts_ns: $crate::observe::now_ns(),
        });
        $crate::observe::record(&__ev);
    }};
}

#[macro_export]
macro_rules! log_trace { ($($t:tt)*) => { $crate::__observe_log!($crate::observe::event::Level::Trace, $($t)*) }; }
#[macro_export]
macro_rules! log_debug { ($($t:tt)*) => { $crate::__observe_log!($crate::observe::event::Level::Debug, $($t)*) }; }
#[macro_export]
macro_rules! log_info  { ($($t:tt)*) => { $crate::__observe_log!($crate::observe::event::Level::Info,  $($t)*) }; }
#[macro_export]
macro_rules! log_warn  { ($($t:tt)*) => { $crate::__observe_log!($crate::observe::event::Level::Warn,  $($t)*) }; }
#[macro_export]
macro_rules! log_error { ($($t:tt)*) => { $crate::__observe_log!($crate::observe::event::Level::Error, $($t)*) }; }

#[macro_export]
macro_rules! __observe_metric {
    ($kind:expr, $name:expr, $value:expr, unit = $unit:ident $(; $($k:ident = $v:expr),+ $(,)?)?) => {{
        let __tags = [ $( $( $crate::__observe_tag!($k = $v) ),+ )? ];
        let __ev = $crate::observe::event::Event::Metric($crate::observe::event::MetricEvent {
            name: $name,
            kind: $kind,
            value: $crate::observe::IntoMetricValue::into_metric_value($value),
            unit: $crate::observe::event::Unit::$unit,
            tags: &__tags,
            ts_ns: $crate::observe::now_ns(),
        });
        $crate::observe::record(&__ev);
    }};
    ($kind:expr, $name:expr, $value:expr $(; $($k:ident = $v:expr),+ $(,)?)?) => {
        $crate::__observe_metric!($kind, $name, $value, unit = None $(; $($k = $v),+)?)
    };
}

#[macro_export]
macro_rules! metric_counter      { ($($t:tt)*) => { $crate::__observe_metric!($crate::observe::event::MetricKind::Counter,      $($t)*) }; }
#[macro_export]
macro_rules! metric_gauge        { ($($t:tt)*) => { $crate::__observe_metric!($crate::observe::event::MetricKind::Gauge,        $($t)*) }; }
#[macro_export]
macro_rules! metric_histogram    { ($($t:tt)*) => { $crate::__observe_metric!($crate::observe::event::MetricKind::Histogram,    $($t)*) }; }
#[macro_export]
macro_rules! metric_distribution { ($($t:tt)*) => { $crate::__observe_metric!($crate::observe::event::MetricKind::Distribution, $($t)*) }; }

/// Time the body and emit a SpanStart/SpanEnd pair around it.
///
/// The base plan's open question on span model resolved to "timed log pairs":
/// we just need wall-clock durations of AT commands, not full OTel parent IDs.
#[macro_export]
macro_rules! span {
    ($name:expr $(; $($k:ident = $v:expr),+ $(,)?)? => $body:block) => {{
        let __id = $crate::observe::next_span_id();
        let __fields = [ $( $( $crate::__observe_field!($k = $v) ),+ )? ];
        let __start_ns = $crate::observe::now_ns();
        $crate::observe::record(&$crate::observe::event::Event::SpanStart(
            $crate::observe::event::SpanEvent {
                id: __id,
                name: $name,
                fields: &__fields,
                ts_ns: __start_ns,
            },
        ));
        let __out = { $body };
        $crate::observe::record(&$crate::observe::event::Event::SpanEnd {
            id: __id,
            ts_ns: $crate::observe::now_ns(),
        });
        __out
    }};
}
