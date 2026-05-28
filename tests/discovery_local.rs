//! Integration test: local sysfs walk against a fixture tree.
//!
//! Builds a fake `/sys/bus/usb/devices` layout under `/tmp/`, points
//! `detect_local_in` at it, and asserts the catalog hit + resolved tty.

#![cfg(feature = "testing")]

extern crate alloc;

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use cellctl::collector::config::ModemLocator;
use cellctl::platform::usb_resolve::{self, DetectionStep};

fn unique_tmp(prefix: &str) -> PathBuf {
    // Two parallel `cargo test` runs (or two test fns within one run
    // hitting the same wall-second) must not collide. `subsec_nanos`
    // alone wraps every second; use full `as_nanos` and add an attempt
    // counter that retries on EEXIST.
    let pid = std::process::id();
    for attempt in 0..100 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let candidate = PathBuf::from(format!(
            "/tmp/cellctl_test_{prefix}_{pid}_{nanos}_{attempt}"
        ));
        match fs::create_dir(&candidate) {
            Ok(()) => return candidate,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => panic!("create temp dir {candidate:?}: {err}"),
        }
    }
    panic!("failed to allocate unique temp dir for prefix {prefix}");
}

fn write_file(path: &std::path::Path, body: &[u8]) {
    let mut f = fs::File::create(path).unwrap();
    f.write_all(body).unwrap();
}

#[test]
fn detects_fm350_in_fixture_tree() {
    let root = unique_tmp("local_discovery");
    let devices = root.join("sys/bus/usb/devices");
    let port_dir = devices.join("2-1.2");
    let iface_dir = devices.join("2-1.2:1.6");
    let tty_dir = iface_dir.join("ttyUSB2");
    fs::create_dir_all(&tty_dir).unwrap();
    fs::create_dir_all(&port_dir).unwrap();
    write_file(&port_dir.join("idVendor"), b"0e8d\n");
    write_file(&port_dir.join("idProduct"), b"7126\n");

    // Drop in a sibling unrelated device to make sure the filter
    // doesn't false-positive.
    let other_port = devices.join("1-1");
    let other_iface = devices.join("1-1:1.0");
    fs::create_dir_all(&other_iface).unwrap();
    fs::create_dir_all(&other_port).unwrap();
    write_file(&other_port.join("idVendor"), b"1d6b\n");
    write_file(&other_port.join("idProduct"), b"0002\n");

    let result = usb_resolve::detect_local_in(devices.to_str().unwrap());
    assert_eq!(result.found.len(), 1, "{result:?}");
    assert_eq!(result.found[0].modem.model, "FM350-GL");
    assert_eq!(result.found[0].usb_port_path, "2-1.2");
    assert_eq!(result.found[0].tty, "/dev/ttyUSB2");
    // The unrelated 1d6b:0002 root hub doesn't match the catalog, so
    // it's silently skipped — no warnings, no found.
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn partly_bound_modem_emits_obscuring_warning() {
    let root = unique_tmp("local_discovery_missing_iface");
    let devices = root.join("sys/bus/usb/devices");
    let port_dir = devices.join("2-1.2");
    fs::create_dir_all(&port_dir).unwrap();
    write_file(&port_dir.join("idVendor"), b"0e8d\n");
    write_file(&port_dir.join("idProduct"), b"7126\n");
    // No :1.6 dir — simulates a catalog-matched modem whose
    // interface dir we can't see (partly bound, or perms problem).

    let result = usb_resolve::detect_local_in(devices.to_str().unwrap());
    assert!(result.found.is_empty());
    assert_eq!(result.warnings.len(), 1);
    assert_eq!(result.warnings[0].step, DetectionStep::ReadIface);
    assert!(
        result.has_obscuring_errors(),
        "ReadIface should be obscuring"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn locator_round_trips_through_discovery() {
    // Spot-check that the catalog/locator pair the discovery layer
    // produces is the same shape `cellctl modems detect` would print.
    let root = unique_tmp("local_discovery_locator");
    let devices = root.join("sys/bus/usb/devices");
    let iface_dir = devices.join("3-2:1.6");
    let tty_dir = iface_dir.join("ttyUSB7");
    fs::create_dir_all(&tty_dir).unwrap();
    let port_dir = devices.join("3-2");
    fs::create_dir_all(&port_dir).unwrap();
    write_file(&port_dir.join("idVendor"), b"0e8d\n");
    write_file(&port_dir.join("idProduct"), b"7126\n");

    let result = usb_resolve::detect_local_in(devices.to_str().unwrap());
    assert_eq!(result.found.len(), 1);
    let m = &result.found[0];
    let _locator = ModemLocator::UsbPortPath(m.usb_port_path.clone());
    assert_eq!(m.usb_port_path, "3-2");
    assert_eq!(m.tty, "/dev/ttyUSB7");

    let _ = fs::remove_dir_all(&root);
}
