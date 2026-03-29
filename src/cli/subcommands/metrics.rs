//! `cellctl metrics-once` subcommand.
//!
//! Run one sweep against one configured modem and dump the would-be-emitted
//! metric stream to stdout. Replaces `DRY_RUN=1 ./fm350-metrics.sh` for ops
//! debugging and the dashboard-parity check.

extern crate alloc;

use alloc::string::String;

use crate::collector::config::{DaemonConfig, ModemConfig};

#[derive(Debug, Eq, PartialEq)]
pub enum MetricsOnceError {
    UnknownModem(String),
    NoModems,
}

/// Resolve the modem to sweep. If `name` is `None`, picks the first config
/// entry; otherwise looks for an exact match. Surfaces a typed error so the
/// CLI dispatch can map it to a non-zero exit code without producing a
/// hand-edited error message at the call site.
pub fn pick_modem<'a>(
    cfg: &'a DaemonConfig,
    name: Option<&str>,
) -> Result<&'a ModemConfig, MetricsOnceError> {
    if cfg.modems.is_empty() {
        return Err(MetricsOnceError::NoModems);
    }
    match name {
        None => Ok(&cfg.modems[0]),
        Some(n) => cfg
            .modems
            .iter()
            .find(|m| m.name == n)
            .ok_or_else(|| MetricsOnceError::UnknownModem(n.into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collector::config::{
        CollectorSection, DaemonSection, DatadogSink, ModemLocator, SinkConfig,
    };
    use alloc::string::ToString;

    fn cfg(names: &[&str]) -> DaemonConfig {
        DaemonConfig {
            daemon: DaemonSection::default(),
            sink: SinkConfig {
                datadog: DatadogSink::default(),
            },
            collector: CollectorSection::default(),
            modems: names
                .iter()
                .map(|n| ModemConfig {
                    name: (*n).to_string(),
                    locator: ModemLocator::UsbPortPath("2-1.2".into()),
                    baud: None,
                    session: Default::default(),
                })
                .collect(),
        }
    }

    #[test]
    fn no_modems_errors() {
        assert_eq!(
            pick_modem(&cfg(&[]), None).unwrap_err(),
            MetricsOnceError::NoModems
        );
    }

    #[test]
    fn first_when_unspecified() {
        let c = cfg(&["a", "b"]);
        let m = pick_modem(&c, None).unwrap();
        assert_eq!(m.name, "a");
    }

    #[test]
    fn exact_match() {
        let c = cfg(&["a", "b"]);
        let m = pick_modem(&c, Some("b")).unwrap();
        assert_eq!(m.name, "b");
    }

    #[test]
    fn unknown_returns_err() {
        let c = cfg(&["a"]);
        let err = pick_modem(&c, Some("zzz")).unwrap_err();
        assert!(matches!(err, MetricsOnceError::UnknownModem(_)));
    }
}
