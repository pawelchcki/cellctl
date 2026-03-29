//! `cellctl ctl <method> [json-args]` — UBUS client for the running
//! daemon's `cellctl` object. Replaces the old JSON-line socket
//! client; goes over the standard ubus broker (`/var/run/ubus.sock`
//! or whatever `--sock=...` points at).
//!
//! ```text
//! $ cellctl ctl status_serving_cell
//! {"plmn":"260/06","tac":4321,...}
//! $ cellctl ctl sms_send '{"to":"+14155551212","body":"hi"}'
//! {"id":17}
//! ```
//!
//! Accepts JSON args for ergonomic parity with the old surface.
//! The args object is converted to a blobmsg TABLE before INVOKE;
//! the reply blobmsg is rendered back to JSON via
//! [`ubus::blobmsg::to_json`] so existing scripts that pipe through
//! `jq` keep working.

use alloc::string::String;
use alloc::vec::Vec;

use serde_json::{json, Value};

use ubus::blobmsg::to_json;
use ubus::client::UbusClient;

use crate::platform::unix_sock::UnixUbusTransport;
use crate::ubus_methods;

const DEFAULT_SOCKET: &str = "/var/run/ubus.sock";
const DEFAULT_OBJECT: &str = "cellctl";

const USAGE: &str = "\
usage: cellctl ctl <method> [json-args] [--sock=/var/run/ubus.sock] [--object=cellctl] [--modem=<name>]

Every method except `modems_list` requires `modem: <name>`. Pass it
either as a JSON-args field or via `--modem=<name>` (or the
$CELLCTL_MODEM env var); the flag/env are merged into the JSON
args before INVOKE.

methods:
  ping
  metrics_snapshot
  modems_list
  status_serving_cell --modem=modem0
  sms_list --modem=modem0 '{\"kind\":\"inbox\",\"limit\":10}'
  sms_read --modem=modem0 '{\"kind\":\"inbox\",\"id\":42}'
  sms_send --modem=modem0 '{\"to\":\"+14155551212\",\"body\":\"hello\"}'
  sms_delete --modem=modem0 '{\"kind\":\"inbox\",\"id\":42}'
";

/// Result of the pre-network argv parse: either a parsed
/// invocation, an early-exit code (help / usage error), or the
/// arguments to push through to the broker. Split out from
/// `cli_dispatch` so the parsing branches can be tested without a
/// live socket.
#[cfg_attr(test, derive(Debug))]
pub(crate) enum ParsedArgs {
    /// `--help` / `-h` was given. Print usage and exit 0.
    Help,
    /// Argv parsing rejected the input. Print stderr message and
    /// exit with the given code (typically EX_USAGE=64).
    Usage { code: i32, msg: String },
    /// Ready to invoke.
    Invoke {
        method: String,
        args: Value,
        sock_path: String,
        object: String,
    },
}

pub(crate) fn parse_argv(args: Vec<String>) -> ParsedArgs {
    parse_argv_with_env(args, read_cellctl_modem_env())
}

/// Read `$CELLCTL_MODEM` from `/proc/self/environ`. Reuses the
/// `collector::config::read_env` helper (which goes via
/// `/proc/self/environ` rather than libc `getenv` so the
/// freestanding nolibc bin can read env vars).
fn read_cellctl_modem_env() -> Option<String> {
    crate::collector::config::read_env("CELLCTL_MODEM").filter(|s| !s.is_empty())
}

pub(crate) fn parse_argv_with_env(args: Vec<String>, env_modem: Option<String>) -> ParsedArgs {
    use alloc::format;
    let mut method: Option<String> = None;
    let mut json_args: Option<String> = None;
    let mut sock_path: String = DEFAULT_SOCKET.into();
    let mut object: String = DEFAULT_OBJECT.into();
    let mut modem_flag: Option<String> = None;

    for a in args.into_iter() {
        if let Some(v) = a.strip_prefix("--sock=") {
            sock_path = v.into();
        } else if let Some(v) = a.strip_prefix("--object=") {
            object = v.into();
        } else if let Some(v) = a.strip_prefix("--modem=") {
            modem_flag = Some(v.into());
        } else if a == "--help" || a == "-h" {
            return ParsedArgs::Help;
        } else if a.starts_with('-') {
            // Reject anything else that looks like a flag so a typo
            // (e.g. `--verbsoe`) surfaces as a usage error instead of
            // being silently assigned as the method name and bottoming
            // out as "method not found" later from the broker.
            return ParsedArgs::Usage {
                code: 64,
                msg: format!("ctl: unknown flag: {a}"),
            };
        } else if method.is_none() {
            method = Some(a);
        } else if json_args.is_none() {
            json_args = Some(a);
        } else {
            return ParsedArgs::Usage {
                code: 64,
                msg: format!("ctl: unexpected arg: {a}"),
            };
        }
    }
    let method = match method {
        Some(m) => m,
        None => {
            return ParsedArgs::Usage {
                code: 64,
                msg: USAGE.into(),
            };
        }
    };
    let mut args_value = match json_args {
        Some(s) => match serde_json::from_str::<Value>(&s) {
            Ok(v) => v,
            Err(e) => {
                return ParsedArgs::Usage {
                    code: 64,
                    msg: format!("ctl: bad json args: {e}"),
                };
            }
        },
        None => json!({}),
    };
    // Resolve `modem` precedence: explicit JSON field wins, then
    // `--modem=`, then `$CELLCTL_MODEM`. The flag/env merge is a
    // convenience for scripted callers — production daemons enforce
    // `modem` strictly, so a missing one still bottoms out at
    // STATUS=-3 from the broker. `modems_list` is the documented
    // exception (it's the only method that doesn't take `modem`).
    if method != "modems_list" {
        if let Value::Object(map) = &mut args_value {
            if !map.contains_key("modem") {
                if let Some(name) = modem_flag.or(env_modem) {
                    map.insert("modem".into(), Value::String(name));
                }
            }
        }
    }
    ParsedArgs::Invoke {
        method,
        args: args_value,
        sock_path,
        object,
    }
}

pub fn cli_dispatch(args: Vec<String>) -> i32 {
    let (method, args_json, sock_path, object) = match parse_argv(args) {
        ParsedArgs::Help => {
            nolibc_rt::println!("{USAGE}");
            return 0;
        }
        ParsedArgs::Usage { code, msg } => {
            nolibc_rt::eprintln!("{msg}");
            return code;
        }
        ParsedArgs::Invoke {
            method,
            args,
            sock_path,
            object,
        } => (method, args, sock_path, object),
    };

    // Build the args blobmsg the same way the daemon-side handlers
    // expect — outer TABLE wrapping the named scalars/arrays.
    let args_blobmsg = match ubus_methods::json_reply(&args_json) {
        Ok(b) => b,
        Err(e) => {
            nolibc_rt::eprintln!("ctl: encode args: {e}");
            return 1;
        }
    };

    let transport = match UnixUbusTransport::connect(&sock_path) {
        Ok(t) => t,
        Err(e) => {
            nolibc_rt::eprintln!("ctl: connect {sock_path}: {e}");
            return 1;
        }
    };
    let mut client = match UbusClient::connect(transport) {
        Ok(c) => c,
        Err(e) => {
            nolibc_rt::eprintln!("ctl: hello: {e}");
            return 1;
        }
    };
    let obj_id = match client.lookup(&object) {
        Ok(id) => id,
        Err(e) => {
            nolibc_rt::eprintln!("ctl: lookup {object}: {e}");
            return 1;
        }
    };
    let reply = match client.invoke(obj_id, &method, &args_blobmsg) {
        Ok(r) => r,
        Err(e) => {
            nolibc_rt::eprintln!("ctl: invoke {method}: {e}");
            return 1;
        }
    };

    // `recv_invoke_reply` strips the outer TABLE wrapper, so
    // `to_json(reply, true)` produces a `{...}` object directly.
    nolibc_rt::println!("{}", to_json(&reply, true));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn no_method_prints_usage_with_64() {
        match parse_argv(argv(&[])) {
            ParsedArgs::Usage { code: 64, msg } => assert!(msg.contains("usage:"), "{msg}"),
            other => panic!("expected Usage(64, USAGE), got {other:?}"),
        }
    }

    #[test]
    fn help_short_and_long_flag_returns_help() {
        assert!(matches!(parse_argv(argv(&["--help"])), ParsedArgs::Help));
        assert!(matches!(parse_argv(argv(&["-h"])), ParsedArgs::Help));
    }

    #[test]
    fn bare_method_no_args_uses_empty_object() {
        match parse_argv(argv(&["ping"])) {
            ParsedArgs::Invoke {
                method,
                args,
                sock_path,
                object,
            } => {
                assert_eq!(method, "ping");
                assert_eq!(args, json!({}));
                assert_eq!(sock_path, DEFAULT_SOCKET);
                assert_eq!(object, DEFAULT_OBJECT);
            }
            other => panic!("expected Invoke, got {other:?}"),
        }
    }

    #[test]
    fn method_with_json_args_parses_value() {
        match parse_argv(argv(&["sms_send", r#"{"to":"+1","body":"hi"}"#])) {
            ParsedArgs::Invoke { method, args, .. } => {
                assert_eq!(method, "sms_send");
                assert_eq!(args.get("to").and_then(|x| x.as_str()), Some("+1"));
                assert_eq!(args.get("body").and_then(|x| x.as_str()), Some("hi"));
            }
            other => panic!("expected Invoke, got {other:?}"),
        }
    }

    #[test]
    fn malformed_json_args_returns_64() {
        match parse_argv(argv(&["sms_send", "{not json"])) {
            ParsedArgs::Usage { code: 64, msg } => assert!(msg.contains("bad json"), "{msg}"),
            other => panic!("expected Usage(64), got {other:?}"),
        }
    }

    #[test]
    fn unknown_flag_returns_64() {
        // Typo'd flag should error out, not silently become the
        // method name (which would later 404 at the broker as
        // "method not found").
        match parse_argv(argv(&["--verbsoe", "ping"])) {
            ParsedArgs::Usage { code: 64, msg } => assert!(msg.contains("unknown flag"), "{msg}"),
            other => panic!("expected Usage(64), got {other:?}"),
        }
    }

    #[test]
    fn unknown_flag_after_method_returns_64() {
        match parse_argv(argv(&["ping", "--unknown"])) {
            ParsedArgs::Usage { code: 64, msg } => assert!(msg.contains("unknown flag"), "{msg}"),
            other => panic!("expected Usage(64), got {other:?}"),
        }
    }

    #[test]
    fn extra_positional_arg_returns_64() {
        match parse_argv(argv(&["ping", "{}", "extra"])) {
            ParsedArgs::Usage { code: 64, msg } => assert!(msg.contains("unexpected"), "{msg}"),
            other => panic!("expected Usage(64), got {other:?}"),
        }
    }

    #[test]
    fn sock_and_object_overrides_take_effect() {
        match parse_argv(argv(&["--sock=/tmp/u.sock", "ping", "--object=other"])) {
            ParsedArgs::Invoke {
                method,
                sock_path,
                object,
                ..
            } => {
                assert_eq!(method, "ping");
                assert_eq!(sock_path, "/tmp/u.sock");
                assert_eq!(object, "other");
            }
            other => panic!("expected Invoke, got {other:?}"),
        }
    }

    #[test]
    fn flags_can_appear_after_positionals() {
        // `--sock=` and `--object=` are recognised regardless of
        // position so users can write either `cellctl ctl --sock=X
        // ping` or `cellctl ctl ping --sock=X`.
        match parse_argv(argv(&["ping", "--sock=/tmp/u.sock"])) {
            ParsedArgs::Invoke {
                method, sock_path, ..
            } => {
                assert_eq!(method, "ping");
                assert_eq!(sock_path, "/tmp/u.sock");
            }
            other => panic!("expected Invoke, got {other:?}"),
        }
    }

    #[test]
    fn modem_flag_merges_into_args_when_absent() {
        match parse_argv_with_env(argv(&["status_serving_cell", "--modem=modem1"]), None) {
            ParsedArgs::Invoke { method, args, .. } => {
                assert_eq!(method, "status_serving_cell");
                assert_eq!(args.get("modem").and_then(|x| x.as_str()), Some("modem1"));
            }
            other => panic!("expected Invoke, got {other:?}"),
        }
    }

    #[test]
    fn explicit_json_modem_wins_over_flag() {
        match parse_argv_with_env(
            argv(&[
                "status_serving_cell",
                "{\"modem\":\"json-wins\"}",
                "--modem=flag-loses",
            ]),
            None,
        ) {
            ParsedArgs::Invoke { args, .. } => {
                assert_eq!(
                    args.get("modem").and_then(|x| x.as_str()),
                    Some("json-wins")
                );
            }
            other => panic!("expected Invoke, got {other:?}"),
        }
    }

    #[test]
    fn cellctl_modem_env_used_when_flag_absent() {
        match parse_argv_with_env(
            argv(&["status_serving_cell"]),
            Some("env-modem".to_string()),
        ) {
            ParsedArgs::Invoke { args, .. } => {
                assert_eq!(
                    args.get("modem").and_then(|x| x.as_str()),
                    Some("env-modem")
                );
            }
            other => panic!("expected Invoke, got {other:?}"),
        }
    }

    #[test]
    fn modems_list_does_not_get_modem_injected() {
        // Only method that doesn't take `modem` — neither flag nor
        // env should add one (the daemon would reject the unknown
        // field as a forward-compat catch-all if it did).
        match parse_argv_with_env(
            argv(&["modems_list", "--modem=ignored"]),
            Some("env-ignored".to_string()),
        ) {
            ParsedArgs::Invoke { args, .. } => {
                assert!(
                    args.get("modem").is_none(),
                    "modems_list must not receive injected modem; got {args}"
                );
            }
            other => panic!("expected Invoke, got {other:?}"),
        }
    }

    #[test]
    fn empty_object_args_accepted() {
        match parse_argv(argv(&["sms_list", "{}"])) {
            ParsedArgs::Invoke { method, args, .. } => {
                assert_eq!(method, "sms_list");
                assert_eq!(args, json!({}));
            }
            other => panic!("expected Invoke, got {other:?}"),
        }
    }
}
