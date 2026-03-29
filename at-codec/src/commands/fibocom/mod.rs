//! Fibocom-namespace AT vendor commands.
//!
//! Houses commands prefixed `+GT*` on the wire: probing of the
//! `fibocom_modem_at_app` daemon shows these are the ones uniquely owned
//! by Fibocom (others issued by the same daemon are MTK or 3GPP-namespace
//! and live at the flat `commands/` level). Naming the module after the
//! vendor rather than the wire prefix keeps room for future Fibocom
//! additions that don't start with `+GT`.

pub mod cxp_state;
pub mod host_rf_status;
pub mod mcfw_ver;
pub mod pcb_ver_set;
pub mod thermal;
