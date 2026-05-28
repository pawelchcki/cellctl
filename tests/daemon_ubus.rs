//! End-to-end tests of the real `build_object` daemon surface over both
//! brokers through the real `ubus` CLI. Handler-body unit tests remain in
//! `src/ubus_methods.rs`.

#![cfg(feature = "testing")]

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Output;
use std::sync::Arc;

use cellctl::observe::registry::MetricsRegistry;
use cellctl::platform::unix_sock::UnixUbusTransport;
use rstest::rstest;
use ubus::blobmsg::{lookup as blobmsg_lookup, BlobMsgTable};
use ubus::client::UbusClient;
use ubus_testkit::{run_matrix_case, run_matrix_case_with, skip, BrokerOpts, MatrixArm, UbusCli};

#[allow(dead_code)]
mod common;
use common::{AclDir, OwnerThread, TEST_GROUP, TEST_UID, TEST_USER};

const REAL_METHODS: &[&str] = &[
    "ping",
    "metrics_snapshot",
    "modems_list",
    "status_serving_cell",
    "sms_list",
    "sms_read",
    "sms_send",
    "sms_delete",
    "bringup_now",
    "proto_attach",
    "proto_detach",
    "ussd_send",
    "ussd_status",
    "ussd_list",
    "ussd_delete",
    "cell_history",
];

fn expected_methods() -> BTreeSet<&'static str> {
    REAL_METHODS.iter().copied().collect()
}

fn locate_cli_or_skip(test: &str) -> Option<UbusCli> {
    let cli = UbusCli::locate();
    if cli.is_none() {
        skip::or_skip(test, "ubus CLI binary not reachable");
    }
    cli
}

#[allow(clippy::arc_with_non_send_sync)]
fn spawn_real_daemon_object(path: String) -> OwnerThread {
    OwnerThread::spawn(path, || {
        let registry: &'static MetricsRegistry = Box::leak(Box::new(MetricsRegistry::new()));
        // A daemon with no successfully installed modems remains up in production.
        let modems = Arc::new(Vec::new());
        cellctl::ubus_methods::build_object(registry, modems)
    })
}

fn assert_success(out: Output, what: &str) -> String {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{what} failed; stderr: {}",
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8(out.stdout).expect("ubus stdout is UTF-8")
}

fn assert_failure(out: Output, expected_code: i32, expected_stderr: &str, what: &str) {
    assert_eq!(
        out.status.code(),
        Some(expected_code),
        "{what} exit code; stderr: {}",
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(
        String::from_utf8(out.stderr).expect("ubus stderr is UTF-8"),
        expected_stderr,
        "{what} stderr",
    );
}

fn verbose_method_names(output: &str) -> BTreeSet<String> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix('"')?;
            let (name, rest) = rest.split_once('"')?;
            rest.strip_prefix(':')?;
            Some(name.to_owned())
        })
        .collect()
}

fn daemon_object_list_v_body(path: &str, cli: &UbusCli) {
    let owner = spawn_real_daemon_object(path.to_owned());
    owner.wait_ready();

    let stdout = assert_success(
        cli.run(Path::new(path), &["list", "-v", "cellctl"])
            .expect("run ubus list -v cellctl"),
        "ubus list -v cellctl",
    );
    assert_eq!(
        verbose_method_names(&stdout),
        expected_methods().into_iter().map(str::to_owned).collect(),
        "real cellctl object signature changed: {stdout:?}",
    );

    owner.shutdown();
}

#[rstest]
#[case::upstream(MatrixArm::Upstream)]
#[case::rs(MatrixArm::Rs)]
fn daemon_object_list_v_shows_real_signature(#[case] arm: MatrixArm) {
    let Some(cli) = locate_cli_or_skip("daemon_ubus daemon_object_list_v_shows_real_signature")
    else {
        return;
    };
    run_matrix_case(
        "daemon_ubus daemon_object_list_v_shows_real_signature",
        arm,
        &|path| daemon_object_list_v_body(path, &cli),
    );
}

fn daemon_object_cli_calls_body(path: &str, cli: &UbusCli) {
    let socket = Path::new(path);
    let owner = spawn_real_daemon_object(path.to_owned());
    owner.wait_ready();

    let pong: serde_json::Value = serde_json::from_str(&assert_success(
        cli.run(socket, &["call", "cellctl", "ping", "{}"])
            .expect("run ping"),
        "ubus call cellctl ping",
    ))
    .expect("parse ping JSON");
    assert_eq!(pong, serde_json::json!({"pong": true}));

    let modems: serde_json::Value = serde_json::from_str(&assert_success(
        cli.run(socket, &["call", "cellctl", "modems_list", "{}"])
            .expect("run modems_list"),
        "ubus call cellctl modems_list",
    ))
    .expect("parse modems_list JSON");
    assert_eq!(modems, serde_json::json!({"modems": []}));

    let metrics: serde_json::Value = serde_json::from_str(&assert_success(
        cli.run(socket, &["call", "cellctl", "metrics_snapshot", "{}"])
            .expect("run metrics_snapshot"),
        "ubus call cellctl metrics_snapshot",
    ))
    .expect("parse metrics_snapshot JSON");
    assert!(
        metrics.is_object(),
        "metrics_snapshot must return an object"
    );
    assert!(
        metrics
            .get("metrics")
            .is_some_and(serde_json::Value::is_array),
        "metrics_snapshot must contain a metrics array: {metrics}",
    );
    assert!(
        metrics
            .get("ts_unix_ms")
            .is_some_and(serde_json::Value::is_number),
        "metrics_snapshot must contain numeric ts_unix_ms: {metrics}",
    );

    let history: serde_json::Value = serde_json::from_str(&assert_success(
        cli.run(socket, &["call", "cellctl", "cell_history", "{}"])
            .expect("run cell_history"),
        "ubus call cellctl cell_history",
    ))
    .expect("parse cell_history JSON");
    assert!(history.is_object(), "cell_history must return an object");
    assert!(
        history
            .get("cells")
            .is_some_and(serde_json::Value::is_array),
        "cell_history must contain a cells array: {history}",
    );

    owner.shutdown();
}

#[rstest]
#[case::upstream(MatrixArm::Upstream)]
#[case::rs(MatrixArm::Rs)]
fn daemon_object_cli_calls_round_trip(#[case] arm: MatrixArm) {
    let Some(cli) = locate_cli_or_skip("daemon_ubus daemon_object_cli_calls_round_trip") else {
        return;
    };
    run_matrix_case(
        "daemon_ubus daemon_object_cli_calls_round_trip",
        arm,
        &|path| daemon_object_cli_calls_body(path, &cli),
    );
}

fn daemon_object_cli_error_paths_body(path: &str, cli: &UbusCli) {
    let socket = Path::new(path);
    let owner = spawn_real_daemon_object(path.to_owned());
    owner.wait_ready();

    assert_failure(
        cli.run(socket, &["call", "cellctl", "nosuch", "{}"])
            .expect("run unknown method"),
        2,
        "Command failed: ubus call cellctl nosuch {} (Unknown error: -2)\nCommand failed: Invalid argument\n",
        "ubus call unknown method",
    );
    assert_failure(
        cli.run(socket, &["call", "cellctl", "sms_list", "{}"])
            .expect("run sms_list without modem"),
        3,
        "Command failed: ubus call cellctl sms_list {} (Unknown error: -3)\nCommand failed: Method not found\n",
        "ubus call sms_list without modem",
    );
    assert_failure(
        cli.run(
            socket,
            &[
                "call",
                "cellctl",
                "status_serving_cell",
                r#"{"modem":"nope"}"#,
            ],
        )
        .expect("run status_serving_cell for unknown modem"),
        3,
        "Command failed: ubus call cellctl status_serving_cell {\"modem\":\"nope\"} (Unknown error: -3)\nCommand failed: Method not found\n",
        "ubus call status_serving_cell for unknown modem",
    );

    owner.shutdown();
}

#[rstest]
#[case::upstream(MatrixArm::Upstream)]
#[case::rs(MatrixArm::Rs)]
fn daemon_object_cli_error_paths(#[case] arm: MatrixArm) {
    let Some(cli) = locate_cli_or_skip("daemon_ubus daemon_object_cli_error_paths") else {
        return;
    };
    run_matrix_case("daemon_ubus daemon_object_cli_error_paths", arm, &|path| {
        daemon_object_cli_error_paths_body(path, &cli)
    });
}

fn daemon_object_intree_client_body(path: &str) {
    let owner = spawn_real_daemon_object(path.to_owned());
    owner.wait_ready();

    let transport = UnixUbusTransport::connect(path).expect("client connect");
    let mut client = UbusClient::connect(transport).expect("client hello");
    let object_id = client.lookup("cellctl").expect("lookup cellctl");
    let reply = client
        .invoke(object_id, "ping", &BlobMsgTable::empty())
        .expect("invoke ping");
    assert_eq!(
        blobmsg_lookup(&reply, "pong").and_then(|attr| attr.as_bool()),
        Some(true),
    );

    owner.shutdown();
}

#[rstest]
#[case::upstream(MatrixArm::Upstream)]
#[case::rs(MatrixArm::Rs)]
fn daemon_object_intree_client_invokes(#[case] arm: MatrixArm) {
    run_matrix_case(
        "daemon_ubus daemon_object_intree_client_invokes",
        arm,
        &daemon_object_intree_client_body,
    );
}

fn rpcd_granted_methods() -> BTreeSet<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("packaging/luci/files/usr/share/rpcd/acl.d/luci-app-cellctl.json");
    let document: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read rpcd ACL {}: {e}", path.display())),
    )
    .expect("parse rpcd ACL JSON");
    let app = &document["luci-app-cellctl"];

    ["read", "write"]
        .iter()
        .flat_map(|permission| {
            app[permission]["ubus"]["cellctl"]
                .as_array()
                .unwrap_or_else(|| panic!("rpcd ACL {permission}.ubus.cellctl must be an array"))
        })
        .map(|method| {
            method
                .as_str()
                .unwrap_or_else(|| panic!("rpcd ACL method must be a string: {method}"))
                .to_owned()
        })
        .collect()
}

#[test]
fn rpcd_acl_methods_are_real_daemon_methods() {
    let granted = rpcd_granted_methods();
    let real: BTreeSet<String> = expected_methods().into_iter().map(str::to_owned).collect();
    // `ping` and `proto_*` are intentionally not exposed to rpcd/LuCI.
    assert!(
        granted.is_subset(&real),
        "rpcd ACL grants removed or renamed daemon methods: {granted:?}",
    );
}

fn nonroot_opts(acl: &AclDir) -> BrokerOpts {
    BrokerOpts {
        acl_dir: Some(acl.path().to_str().expect("utf-8 acl dir").to_owned()),
        env: vec![
            (
                "UBUS_TESTKIT_PEERCRED".to_owned(),
                format!("{TEST_UID}:{TEST_UID}:1"),
            ),
            (
                "UBUS_TESTKIT_NSS_USERS".to_owned(),
                format!("{TEST_UID}:{TEST_USER},0:root"),
            ),
            (
                "UBUS_TESTKIT_NSS_GROUPS".to_owned(),
                format!("{TEST_UID}:{TEST_GROUP},0:root"),
            ),
        ],
    }
}

fn daemon_object_acl_derived_body(path: &str, cli: &UbusCli) {
    let socket = Path::new(path);
    let owner = spawn_real_daemon_object(path.to_owned());
    owner.wait_ready();

    let _: serde_json::Value = serde_json::from_str(&assert_success(
        cli.run(socket, &["call", "cellctl", "modems_list", "{}"])
            .expect("run granted modems_list"),
        "granted ubus call cellctl modems_list",
    ))
    .expect("parse granted modems_list JSON");
    // Probed: the CLI exits with the NEGATED ubus status truncated to a
    // u8 — -UBUS_STATUS_PERMISSION_DENIED (-6) wraps to 250. Identical
    // on both brokers.
    assert_failure(
        cli.run(socket, &["call", "cellctl", "ping", "{}"])
            .expect("run ungranted ping"),
        250,
        "Command failed: ubus call cellctl ping {} (Permission denied)\n",
        "ungranted ubus call cellctl ping",
    );

    owner.shutdown();
}

#[rstest]
#[case::upstream(MatrixArm::Upstream)]
#[case::rs(MatrixArm::Rs)]
fn daemon_object_acl_derived_grant_allows_granted_and_denies_ungranted(#[case] arm: MatrixArm) {
    let Some(cli) = locate_cli_or_skip(
        "daemon_ubus daemon_object_acl_derived_grant_allows_granted_and_denies_ungranted",
    ) else {
        return;
    };
    let methods = rpcd_granted_methods();
    // rpcd ACL and ubusd -A formats differ, so this derives a ubusd-format
    // grant with the same method set rather than loading the rpcd file itself.
    let grant = serde_json::json!({
        "user": TEST_USER,
        "publish": ["cellctl"],
        "access": {"cellctl": {"methods": methods}},
    });
    let acl = AclDir::with_grant(&serde_json::to_string(&grant).expect("encode derived ACL"));
    let opts = nonroot_opts(&acl);
    run_matrix_case_with(
        "daemon_ubus daemon_object_acl_derived_grant_allows_granted_and_denies_ungranted",
        arm,
        &opts,
        &|path| daemon_object_acl_derived_body(path, &cli),
    );
}
