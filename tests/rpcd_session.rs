//! End-to-end rpcd session ACL tests over both supported ubus brokers.

#![cfg(feature = "testing")]

use std::io;
use std::path::Path;
use std::process::Output;
use std::sync::Arc;

use cellctl::observe::registry::MetricsRegistry;
use rstest::rstest;
use ubus_testkit::{
    skip, RpcdHarness, UbusCli, UbusdHarness, RPCD_LOGIN_READONLY, RPCD_LOGIN_READWRITE,
    RPCD_TEST_PASSWORD,
};

#[allow(dead_code)]
mod common;
use common::OwnerThread;

const SHIPPED_ACL: &str =
    include_str!("../packaging/luci/files/usr/share/rpcd/acl.d/luci-app-cellctl.json");

const READ_METHODS: &[&str] = &[
    "metrics_snapshot",
    "modems_list",
    "status_serving_cell",
    "cell_history",
    "sms_list",
    "sms_read",
    "ussd_list",
    "ussd_status",
];
const WRITE_METHODS: &[&str] = &[
    "sms_send",
    "sms_delete",
    "bringup_now",
    "ussd_send",
    "ussd_delete",
];
const UNGRANTED_METHODS: &[&str] = &["ping", "proto_attach", "proto_detach"];

type BrokerStart = fn() -> io::Result<Option<UbusdHarness>>;

#[allow(clippy::arc_with_non_send_sync)]
fn spawn_real_daemon_object(path: String) -> OwnerThread {
    OwnerThread::spawn(path, || {
        let registry: &'static MetricsRegistry = Box::leak(Box::new(MetricsRegistry::new()));
        let modems = Arc::new(Vec::new());
        cellctl::ubus_methods::build_object(registry, modems)
    })
}

fn assert_success(out: Output, what: &str) -> String {
    assert!(
        out.status.success(),
        "{what} failed; stderr: {}",
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8(out.stdout).expect("ubus stdout is UTF-8")
}

fn login(cli: &UbusCli, socket: &Path, user: &str) -> Option<String> {
    let request = serde_json::json!({"username": user, "password": RPCD_TEST_PASSWORD});
    let output = cli
        .run(socket, &["call", "session", "login", &request.to_string()])
        .expect("run session login");
    if !output.status.success() {
        return None;
    }

    serde_json::from_slice::<serde_json::Value>(&output.stdout)
        .expect("parse successful session login JSON")
        .get("ubus_rpc_session")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

fn access(cli: &UbusCli, socket: &Path, sid: &str, method: &str) -> bool {
    let request = serde_json::json!({
        "ubus_rpc_session": sid,
        "scope": "ubus",
        "object": "cellctl",
        "function": method,
    });
    let output = cli
        .run(socket, &["call", "session", "access", &request.to_string()])
        .expect("run session access");
    let stdout = assert_success(output, "ubus call session access");
    serde_json::from_str::<serde_json::Value>(&stdout)
        .expect("parse session access JSON")
        .get("access")
        .and_then(serde_json::Value::as_bool)
        .expect("session access reply must contain boolean access")
}

fn setup(broker_start: BrokerStart, test: &str) -> Option<(UbusdHarness, UbusCli, RpcdHarness)> {
    let broker = match broker_start() {
        Ok(Some(broker)) => broker,
        Ok(None) => {
            skip::or_skip(test, "broker binary not reachable");
            return None;
        }
        Err(error) => panic!("start broker: {error}"),
    };
    let Some(cli) = UbusCli::locate() else {
        skip::or_skip(test, "ubus CLI binary not reachable");
        return None;
    };
    let rpcd = match RpcdHarness::start(
        broker.socket_path(),
        &[("luci-app-cellctl.json", SHIPPED_ACL)],
    ) {
        Ok(Some(rpcd)) => rpcd,
        Ok(None) => {
            skip::or_skip(test, "rpcd binary not reachable");
            return None;
        }
        Err(error) => panic!("start rpcd: {error}"),
    };

    Some((broker, cli, rpcd))
}

#[rstest]
#[case::upstream(UbusdHarness::start_upstream)]
#[case::rs(UbusdHarness::start_rust)]
fn acl_grant_matrix(#[case] broker_start: BrokerStart) {
    let Some((broker, cli, _rpcd)) = setup(broker_start, "rpcd_session acl_grant_matrix") else {
        return;
    };
    let socket = broker.socket_path();

    let ro = login(&cli, socket, RPCD_LOGIN_READONLY).expect("readonly session login succeeds");
    for method in READ_METHODS {
        assert!(
            access(&cli, socket, &ro, method),
            "readonly session must grant read method {method}",
        );
    }
    for method in WRITE_METHODS {
        assert!(
            !access(&cli, socket, &ro, method),
            "readonly session must not grant write method {method}",
        );
    }
    for method in UNGRANTED_METHODS {
        assert!(
            !access(&cli, socket, &ro, method),
            "readonly session must not grant unlisted method {method}",
        );
    }

    let rw = login(&cli, socket, RPCD_LOGIN_READWRITE).expect("read-write session login succeeds");
    for method in READ_METHODS.iter().chain(WRITE_METHODS) {
        assert!(
            access(&cli, socket, &rw, method),
            "read-write session must grant method {method}",
        );
    }
    for method in UNGRANTED_METHODS {
        assert!(
            !access(&cli, socket, &rw, method),
            "read-write session must not grant unlisted method {method}",
        );
    }

    let request = serde_json::json!({"username": RPCD_LOGIN_READONLY, "password": "wrong"});
    let output = cli
        .run(socket, &["call", "session", "login", &request.to_string()])
        .expect("run wrong-password session login");
    assert!(
        !output.status.success(),
        "wrong-password session login unexpectedly succeeded: {}",
        String::from_utf8_lossy(&output.stdout),
    );
}

#[rstest]
#[case::upstream(UbusdHarness::start_upstream)]
#[case::rs(UbusdHarness::start_rust)]
fn e2e_call_through(#[case] broker_start: BrokerStart) {
    let Some((broker, cli, _rpcd)) = setup(broker_start, "rpcd_session e2e_call_through") else {
        return;
    };
    let socket = broker.socket_path();
    let owner = spawn_real_daemon_object(socket.to_str().expect("UTF-8 socket path").to_owned());
    owner.wait_ready();

    let ro = login(&cli, socket, RPCD_LOGIN_READONLY).expect("readonly session login succeeds");
    assert!(
        access(&cli, socket, &ro, "metrics_snapshot"),
        "readonly session must grant metrics_snapshot",
    );
    let request = serde_json::json!({"ubus_rpc_session": ro});
    let metrics: serde_json::Value = serde_json::from_str(&assert_success(
        cli.run(
            socket,
            &["call", "cellctl", "metrics_snapshot", &request.to_string()],
        )
        .expect("run metrics_snapshot through rpcd session"),
        "ubus call cellctl metrics_snapshot",
    ))
    .expect("parse metrics_snapshot JSON");
    assert!(
        metrics.is_object(),
        "metrics_snapshot must return an object"
    );

    // The direct CLI does not enforce session ACLs; session.access is the proxy oracle.
    assert!(
        !access(&cli, socket, &ro, "sms_send"),
        "readonly session must not grant sms_send",
    );

    owner.shutdown();
}
