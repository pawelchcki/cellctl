//! `cellctl daemon` subcommand.
//!
//! v1 entry point is `cli_dispatch`: parses CLI flags, loads
//! `/etc/config/cellctl` (UCI), opens the TTY, registers a `cellctl`
//! ubus object, and runs a foreground tick loop that drains pending
//! ubus invocations and ticks the SMS role until interrupted.
//!
//! `dispatch` (below) is the planned multi-modem successor that
//! delegates concrete I/O to `platform::*` (tty open, signalfd,
//! thread spawn). It currently `todo!()`s; the per-modem collector
//! loop and Datadog sink wiring land with that entry point, not the
//! current single-modem path.

use crate::collector::config::DaemonConfig;

/// Result from `run`. Returned to the caller (CLI dispatch) which converts
/// it into a process exit code.
#[derive(Debug, Eq, PartialEq)]
pub enum DaemonExit {
    /// Loaded config + initialised collectors. Returned by the loop on
    /// SIGTERM/SIGINT.
    Stopped,
    /// Config file missing/unreadable.
    ConfigIo,
    /// Config parse error.
    ConfigParse,
    /// Failed to open one or more modem ttys.
    TransportOpen,
}

/// Top-level entry. Concrete I/O (config read, tty open, signal wait) lives
/// in the platform layer so this function stays pure-logic and testable.
///
/// The body lands once `platform::*` glue (tty open, signalfd, thread
/// spawn) is wired; until then this stub deliberately panics rather than
/// silently returning success, so a CLI that calls into it before the
/// platform layer lands fails loudly.
pub fn dispatch(_config_path: &str) -> DaemonExit {
    todo!("daemon loop: requires platform::{{tty,signalfd,thread}} glue")
}

/// CLI entrypoint for `cellctl daemon`. v1 only knows the SMS role and
/// runs it in a foreground polling loop until interrupted. Writes a pid
/// file under `--state-dir` so `cellctl sms wait` can detect us.
pub fn cli_dispatch(args: alloc::vec::Vec<alloc::string::String>) -> i32 {
    use alloc::format;
    use core::time::Duration;
    use rustix::fs::{Mode, OFlags};

    use crate::sms::daemon_role::SmsRole;
    use crate::sms::session_modem::SessionModemBus;
    use crate::sms::JsonlStorage;

    // Modem device locator. Accepts either:
    //   * a filesystem path (`/dev/ttyUSB12`) — opened directly as a tty
    //   * a USB port (`2-1.1`) — resolved to its current AT tty via sysfs
    // Detection is by leading `/`. The latter survives kernel ttyUSB
    // enumeration shuffles across reboots; the former does not.
    let mut device: Option<alloc::string::String> = None;
    let mut state_dir: alloc::string::String = "/var/lib/cellctl".into();
    let mut config_path: Option<alloc::string::String> = None;
    let mut ubus_sock: alloc::string::String = "/var/run/ubus.sock".into();
    // Operator-visible name applied to a single-modem CLI override
    // (`--device=…`); a multi-modem UCI never reaches this path.
    let mut modem_name: alloc::string::String = "modem0".into();
    let mut require_ubus: bool = false;
    // CLI override of `SessionConfig.reconcile`. `None` = leave config /
    // default in place; `Some(true|false)` = explicit operator opt-in/out.
    let mut reconcile_cli: Option<bool> = None;
    // CLI override of `SessionConfig.apn`.
    let mut apn_cli: Option<alloc::string::String> = None;
    let mut iter = args.into_iter();
    while let Some(a) = iter.next() {
        if let Some(v) = a.strip_prefix("--device=") {
            device = Some(v.into());
        } else if a == "--device" {
            match iter.next() {
                Some(v) => device = Some(v),
                None => {
                    nolibc_rt::eprintln!(
                        "daemon: --device requires a value (e.g. 2-1.1 or /dev/ttyUSB12)"
                    );
                    return 64;
                }
            }
        } else if let Some(v) = a.strip_prefix("--state-dir=") {
            state_dir = v.into();
        } else if let Some(v) = a.strip_prefix("--config=") {
            config_path = Some(v.into());
        } else if let Some(v) = a.strip_prefix("--ubus-socket=") {
            ubus_sock = v.into();
        } else if a == "--ubus-socket" {
            match iter.next() {
                Some(v) => ubus_sock = v,
                None => {
                    nolibc_rt::eprintln!("daemon: --ubus-socket requires a value");
                    return 64;
                }
            }
        } else if let Some(v) = a.strip_prefix("--modem-name=") {
            modem_name = v.into();
        } else if a == "--modem-name" {
            match iter.next() {
                Some(v) => modem_name = v,
                None => {
                    nolibc_rt::eprintln!("daemon: --modem-name requires a value");
                    return 64;
                }
            }
        } else if a == "--require-ubus" {
            require_ubus = true;
        } else if a == "--reconcile" {
            reconcile_cli = Some(true);
        } else if a == "--no-reconcile" {
            reconcile_cli = Some(false);
        } else if a.starts_with("--netdev=") || a == "--netdev" {
            // `--netdev=` was the v0 single-modem shortcut for setting
            // `option netdev` on the modem's UCI block. Now superseded
            // by the netifd proto handler — netifd resolves the kernel
            // netdev itself via the bound `config interface` block, so
            // there's nothing for cellctl to set. Tolerated as a no-op
            // for one release; consume any attached value (`=foo` or
            // ` foo`) so it doesn't bleed into the next arg.
            if a == "--netdev" {
                let _ = iter.next();
            }
            nolibc_rt::eprintln!(
                "daemon: --netdev is deprecated and ignored; netifd resolves the netdev"
            );
        } else if let Some(v) = a.strip_prefix("--apn=") {
            apn_cli = Some(v.into());
        } else if a == "--apn" {
            match iter.next() {
                Some(v) => apn_cli = Some(v),
                None => {
                    nolibc_rt::eprintln!("daemon: --apn requires a value");
                    return 64;
                }
            }
        } else if a == "--embed-ubusd" || a.starts_with("--embed-ubusd=") {
            // Embed mode is a Phase 3 follow-up. The `cellctl` bin
            // is no_std + no_main (single-threaded, no `std::thread`
            // spawn primitive available without pulling in std), so
            // the dev-loop convenience of "single binary, no
            // separate broker" requires extra plumbing we haven't
            // landed yet. Run an OpenWrt `ubusd` (or the development
            // `ubusd-rs` broker from ubus-zero) separately for now.
            nolibc_rt::eprintln!(
                "daemon: --embed-ubusd is not yet supported on this build; \
                 spawn ubusd separately"
            );
            return 64;
        } else if a == "--help" || a == "-h" {
            nolibc_rt::println!(
                "usage: cellctl daemon [--device=<2-1.1 | /dev/ttyUSB12> | --config=/etc/config/cellctl] \
                 [--state-dir=/var/lib/cellctl] [--ubus-socket=/var/run/ubus.sock] \
                 [--modem-name=modem0] [--require-ubus] \
                 [--apn=<name>] [--reconcile|--no-reconcile]"
            );
            return 0;
        } else {
            nolibc_rt::eprintln!("daemon: unknown arg: {a}");
            return 64;
        }
    }
    // Block SIGHUP early — before any thread is spawned and before
    // anything observable starts (no AT session yet, no pidfile,
    // nothing for an inopportune SIGHUP to corrupt). Linux thread
    // masks inherit from the spawning thread, so doing this at the
    // top of cli_dispatch covers any future spawn site.
    //
    // Fatal on failure: if the mask isn't set, the next
    // `procd_send_signal cellctl` (default SIGHUP) would terminate
    // us with no clean shutdown of the AT session and no log
    // breadcrumb pointing at the cause. Exit EX_OSERR so procd
    // respawns and the failure surfaces.
    if let Err(e) = crate::platform::signal::block_sighup() {
        nolibc_rt::eprintln!("daemon: block SIGHUP: {e:?} (fatal — supervisor will respawn)");
        return 71;
    }

    let config_path_explicit = config_path.is_some();
    let cfg_default = "/etc/config/cellctl";
    let cfg_path = config_path.as_deref().unwrap_or(cfg_default);
    let mut uci_cfg = match crate::collector::uci::load(cfg_path) {
        Ok(c) => c,
        Err(crate::collector::uci::UciErr::NotFound) if !config_path_explicit => {
            crate::collector::uci::CellctlUci::default()
        }
        Err(e) => {
            if config_path_explicit {
                // Explicit `--config=...` must be fatal — silently
                // dropping back to CLI defaults would mask a typo or
                // a permissions bug.
                nolibc_rt::eprintln!("daemon: read {cfg_path}: {e}");
                return 78; // EX_CONFIG
            }
            nolibc_rt::eprintln!("daemon: read {cfg_path}: {e} (continuing with CLI args)");
            crate::collector::uci::CellctlUci::default()
        }
    };
    if let Some(s) = uci_cfg.daemon.state_dir() {
        state_dir = s.into();
    }

    // CLI `--device=` synthesises a single-modem entry when UCI has
    // none (or an empty file). It's a single-modem-only convenience —
    // refuse it loudly when UCI already declares multiple modems so
    // the operator doesn't unintentionally clobber `modem0`'s settings.
    if let Some(d) = device.take() {
        if uci_cfg.modems.len() > 1 {
            nolibc_rt::eprintln!(
                "daemon: --device is single-modem-only, but UCI declares {} modems; \
                 remove --device or trim the UCI config",
                uci_cfg.modems.len()
            );
            return 64;
        }
        if uci_cfg.modems.is_empty() {
            let mut m = crate::collector::uci::ModemUci::with_name(modem_name.clone());
            m.set_device(d);
            uci_cfg.modems.push(m);
        } else {
            // Single existing UCI modem: --device overrides its locator.
            uci_cfg.modems[0].set_device(d);
        }
    }
    if let Some(a) = apn_cli.take() {
        if uci_cfg.modems.len() > 1 {
            nolibc_rt::eprintln!(
                "daemon: --apn is single-modem-only, but UCI declares {} modems",
                uci_cfg.modems.len()
            );
            return 64;
        }
        ensure_first_modem(&mut uci_cfg, &modem_name).set_apn(a);
    }
    if let Some(b) = reconcile_cli.take() {
        if uci_cfg.modems.len() > 1 {
            nolibc_rt::eprintln!(
                "daemon: --reconcile/--no-reconcile is single-modem-only, but UCI declares {} modems",
                uci_cfg.modems.len()
            );
            return 64;
        }
        ensure_first_modem(&mut uci_cfg, &modem_name).set_reconcile(b);
    }

    if uci_cfg.modems.is_empty() {
        nolibc_rt::eprintln!(
            "daemon: no modems configured. Add `config modem 'modem0'` blocks to \
             /etc/config/cellctl, or pass --device=<2-1.1 | /dev/ttyUSB12>"
        );
        return 64;
    }

    // Pre-create the per-modem state subdirs so each `JsonlStorage`'s
    // own `mkdir(state_dir/sms)` succeeds. The init script's `mkdir
    // -p $state_dir` covers the parent; we only need one level here.
    let host = read_hostname();
    // To convert UCI override list entries into engine OverrideSteps.
    // Defaults match the codec's worst-case round-trip budget so a
    // misconfigured override fails fast rather than wedging bringup.
    let to_step = |body: &alloc::string::String| crate::engine::bringup::OverrideStep {
        body: body.clone(),
        expect: "OK".into(),
        timeout_ms: 30_000,
        on_error: crate::engine::bringup::OnError::Abort,
    };
    let mut entries: alloc::vec::Vec<crate::sms::multi_modem::ModemEntry> =
        alloc::vec::Vec::with_capacity(uci_cfg.modems.len());
    // Per-modem hardware errors at startup (USB resolve, tty open,
    // storage open, install) are all log+skip rather than fatal: a
    // wedged second modem must not pull the working first one down
    // with it. Config-shaped errors (missing `option device`) stay
    // fatal — they're operator-fixable without touching the radio.
    for m in uci_cfg.modems.iter() {
        let dev = match m.device() {
            Some(d) => d,
            None => {
                nolibc_rt::eprintln!(
                    "daemon: modem {} has no `option device`; skipping",
                    m.name()
                );
                continue;
            }
        };
        // Filesystem path → open directly. USB-port locator →
        // sysfs-resolve to its current /dev/ttyUSBN. The latter
        // survives kernel TTY enumeration shuffles across reboots;
        // the former does not.
        let tty = if dev.starts_with('/') {
            dev.into()
        } else {
            match crate::platform::usb_resolve::resolve_at_tty(
                dev,
                core::time::Duration::from_secs(60),
            ) {
                Ok(resolved) => {
                    nolibc_rt::eprintln!("daemon: resolved device {dev} → {resolved}");
                    resolved
                }
                Err(e) => {
                    nolibc_rt::eprintln!(
                        "daemon: resolve device {dev} for modem {}: {} (skipping)",
                        m.name(),
                        e.message()
                    );
                    crate::metric_counter!("cellctl.modem.startup_resolve_failed", 1i64; modem = m.name());
                    continue;
                }
            }
        };
        let modem_state_dir = format!("{state_dir}/{}", m.name());
        if let Err(e) = ensure_dir_one_level(&modem_state_dir) {
            nolibc_rt::eprintln!(
                "daemon: mkdir {modem_state_dir} for modem {}: {e:?} (skipping)",
                m.name()
            );
            continue;
        }
        let store = match JsonlStorage::open(&modem_state_dir) {
            Ok(s) => s,
            Err(e) => {
                nolibc_rt::eprintln!(
                    "daemon: open storage at {modem_state_dir} for modem {}: {e} (skipping)",
                    m.name()
                );
                continue;
            }
        };
        let transport = match crate::platform::tty::TtyTransport::open(&tty, 115_200) {
            Ok(t) => t,
            Err(e) => {
                nolibc_rt::eprintln!(
                    "daemon: open {tty} for modem {}: {} (skipping; restart cellctl after recovery)",
                    m.name(),
                    e.message()
                );
                crate::metric_counter!("cellctl.modem.startup_tty_open_failed", 1i64; modem = m.name());
                continue;
            }
        };
        let session = crate::engine::session::cellctl_session(transport);
        let role = SmsRole::new(SessionModemBus::new(session), store.clone());
        // The daemon process is single-threaded — `Arc<Mutex<...>>`
        // gives the ubus method handlers a clonable shared mutable
        // handle alongside the tick-loop borrow. Lint suppression
        // explained in `ubus_methods::build_object`.
        #[allow(clippy::arc_with_non_send_sync)]
        let role = alloc::sync::Arc::new(spin::Mutex::new(role));
        let now0 = crate::platform::clock_now_unix_ms();
        // Per-modem install failure is non-fatal at startup: we log,
        // skip this modem, and continue building the rest. A wedged
        // SIM / dead radio on modem1 must not pull modem0 down with
        // it. The operator can fix the offending modem (USB reset,
        // SIM swap, …) and `/etc/init.d/cellctl restart` to pick it
        // back up. Reconcile-loop retry-on-the-fly is a follow-up;
        // for now restart-to-recover matches the rest of the
        // bootstrap-error doctrine.
        if let Err(e) = role.lock().install(now0) {
            nolibc_rt::eprintln!(
                "daemon: configure modem {}: {e} (skipping; restart cellctl after recovery)",
                m.name()
            );
            crate::metric_counter!("cellctl.modem.startup_install_failed", 1i64; modem = m.name());
            continue;
        }
        // One-shot `AT+CEREG=2` so the periodic sweep's `+CEREG?`
        // queries come back with `<tac>/<ci>/<AcT>` — without this
        // every CEREG response is short-form and `status_serving_cell`
        // only ever exposes operator/PLMN (from COPS), never cell
        // location.
        role.lock().run_collector_bootstrap();

        let mut session_cfg = crate::collector::config::SessionConfig::default();
        if let Some(apn) = m.apn() {
            session_cfg.apn = apn.into();
        }
        if let Some(b) = m.reconcile() {
            session_cfg.reconcile = b;
        }
        if !m.override_pre_pdp().is_empty() {
            session_cfg.overrides.pre_pdp = m.override_pre_pdp().iter().map(to_step).collect();
        }
        if !m.override_post_register().is_empty() {
            session_cfg.overrides.post_register =
                m.override_post_register().iter().map(to_step).collect();
        }
        if session_cfg.apn.is_empty() {
            nolibc_rt::eprintln!(
                "daemon: WARNING — modem {}: apn is empty; CGDCONT will write \"\" \
                 and CGACT will fail on most carriers. \
                 Set `option apn '<carrier-apn>'` on `config modem '{}'`",
                m.name(),
                m.name()
            );
        }

        // UCI `option netdev` is honoured as an initial proto_iface
        // bind for one release so legacy installs keep working
        // without a `/etc/config/network` edit. New deployments
        // should set `proto cellctl` on a `config interface` block;
        // `ifup` then drives proto_attach via the proto handler.
        let initial_iface = m.netdev().map(alloc::string::ToString::to_string);
        if initial_iface.is_some() {
            nolibc_rt::eprintln!(
                "daemon: WARNING — modem {} has `option netdev` set in UCI; \
                 this is deprecated. Switch to `config interface 'mobileN' \
                 option proto 'cellctl' option modem '{}'` in /etc/config/network.",
                m.name(),
                m.name()
            );
        }
        #[allow(clippy::arc_with_non_send_sync)]
        let proto_iface = alloc::sync::Arc::new(spin::Mutex::new(initial_iface));
        #[allow(clippy::arc_with_non_send_sync)]
        let pending_plane = alloc::sync::Arc::new(spin::Mutex::new(None));
        let sweep_cfg_entry = crate::collector::sweep::SweepConfig {
            host: host.clone(),
            modem: m.name().into(),
            proto_iface,
            pending_plane,
            extras: false,
        };
        entries.push(crate::sms::multi_modem::ModemEntry {
            name: m.name().into(),
            role,
            session_cfg,
            sweep_cfg: sweep_cfg_entry,
            tty,
            baud: 115_200,
            store,
            last_published: spin::Mutex::new(None),
        });
    }
    if entries.is_empty() {
        // UCI declared modems but every single one failed install.
        // Stay up rather than crash-looping under procd: the ubus
        // surface is still useful for diagnostics (an empty
        // `modems_list`, plus `cellctl.modem.startup_install_failed`
        // counters point at the cause), and a single
        // `/etc/init.d/cellctl restart` after the operator fixes the
        // offending modem brings everything back in one shot.
        nolibc_rt::eprintln!(
            "daemon: WARNING — all {} configured modem(s) failed startup install; \
             ubus surface stays up but no modems will be reachable until restart",
            uci_cfg.modems.len()
        );
    }
    #[allow(clippy::arc_with_non_send_sync)]
    let modems = alloc::sync::Arc::new(entries);
    // pidfile so the CLI can detect us. Failure here breaks `cellctl
    // sms wait`'s daemon-detection path silently, so surface and exit.
    let pidfile = format!("{state_dir}/cellctl.pid");
    if let Err(e) = write_pidfile(&pidfile) {
        nolibc_rt::eprintln!("daemon: write pidfile {pidfile}: {e}");
        return 2;
    }

    // Wire the metrics registry as the global observer so every
    // `metric_counter!` / `metric_gauge!` site in the codebase
    // populates the snapshot that `cellctl ctl metrics_snapshot`
    // returns. The registry has to outlive the daemon process and
    // be shared with the ubus method closures, so it's leaked once
    // here and the resulting `&'static` reference is handed to both
    // sides. `set_global` is documented as one-call-per-process; a
    // single-modem daemon has no other observer to compose with.
    let registry: &'static crate::observe::registry::MetricsRegistry = alloc::boxed::Box::leak(
        alloc::boxed::Box::new(crate::observe::registry::MetricsRegistry::new()),
    );
    crate::observe::set_global(registry);

    // Connect to the ubus broker and register the `cellctl` object.
    // The default is permissive: a missing broker logs a warning and
    // the AT loop keeps working — that's the right shape for dev
    // boxes with no broker spawned. Production deployments that need
    // the control surface for liveness or scripting should pass
    // `--require-ubus` so a name-collision or ACL reject hard-fails
    // (EX_UNAVAILABLE=69) instead of silently degrading to "object
    // not found" on every `cellctl ctl` call.
    let ubus_conn_result: Result<_, ubus::error::UbusError> = (|| {
        let transport = crate::platform::unix_sock::UnixUbusTransport::connect(&ubus_sock)?;
        let object = crate::ubus_methods::build_object(registry, modems.clone());
        let conn = ubus::server::UbusConnection::connect_and_register(transport, object)?;
        nolibc_rt::eprintln!("daemon: registered cellctl object on {ubus_sock}");
        Ok(conn)
    })();
    let mut ubus_conn = match ubus_conn_result {
        Ok(c) => Some(c),
        Err(e) => {
            if require_ubus {
                nolibc_rt::eprintln!(
                    "daemon: ubus boot ({ubus_sock}): {e} (--require-ubus set; aborting)"
                );
                return 69; // EX_UNAVAILABLE
            }
            nolibc_rt::eprintln!("daemon: ubus boot ({ubus_sock}): {e} (continuing without ubus)");
            None
        }
    };

    // Backoff + circuit-breaker: a wedged transport that returns an
    // error every tick would otherwise pin a CPU. After
    // `MAX_CONSECUTIVE_ERRORS` we exit `EX_TEMPFAIL` so the supervisor
    // restarts us instead of looping.
    const ERROR_BACKOFF: Duration = Duration::from_secs(1);
    const MAX_CONSECUTIVE_ERRORS: u32 = 30;
    // Cellular-collector sweep cadence. CSQ/CEREG/COPS poll once per
    // `SWEEP_INTERVAL_MS`; the result populates the `ServingCell`
    // cache that `status_serving_cell` and `modems_list` read. First
    // sweep fires immediately so a fresh daemon's UI doesn't sit on
    // "No serving cell info yet" for the full interval.
    const SWEEP_INTERVAL_MS: u64 = 30_000;
    // Bringup reconcile cadence. The reconciler's own backoff handles
    // transient-failure retry pacing (30s → 60s → …); this is just the
    // outer "is it time to ask?" interval, kept loose so an idle modem
    // doesn't pay AT-bus cost for a Skip every few seconds.
    const RECONCILE_INTERVAL_MS: u64 = 60_000;
    let mut next_sweep_ms: u64 = 0;
    let mut next_reconcile_ms: u64 = 0;
    let mut consecutive_errors: u32 = 0;
    // Latch + count the last sigtimedwait errno so a persistent
    // fault doesn't spam stderr at tick rate. Logged once per
    // distinct errno; a recovery (Got/None) clears the latch.
    let mut last_sighup_err: Option<rustix::io::Errno> = None;
    loop {
        // SIGHUP → exit cleanly so procd respawns with the new
        // config. We don't reload in place: the tty path and state
        // dir are baked into transport/storage handles that would
        // need re-opening anyway, and the supervisor-restart path is
        // the one production already exercises on every config edit.
        match crate::platform::signal::take_sighup() {
            crate::platform::signal::SigHupPoll::Got => {
                nolibc_rt::eprintln!("daemon: SIGHUP received; exiting for supervisor restart");
                return 0;
            }
            crate::platform::signal::SigHupPoll::None => {
                last_sighup_err = None;
            }
            crate::platform::signal::SigHupPoll::Err(e) => {
                if last_sighup_err != Some(e) {
                    nolibc_rt::eprintln!("daemon: sigtimedwait: {e:?} (suppressing further)");
                    last_sighup_err = Some(e);
                }
            }
        }
        // Drain any pending ubus invocations before the AT tick.
        // Method handlers briefly lock the role; doing them first
        // keeps a slow request from racing with the AT bus lock.
        // The daemon has no separate reactor — `poll_one` is the
        // only mechanism that drains queued INVOKEs, so starving
        // this loop stalls every ubus client.
        while let Some(conn) = ubus_conn.as_mut() {
            match conn.poll_one() {
                Ok(ubus::server::DispatchOutcome::Idle) => break,
                Ok(ubus::server::DispatchOutcome::Handled)
                | Ok(ubus::server::DispatchOutcome::Ignored(_)) => continue,
                Ok(ubus::server::DispatchOutcome::HandlerErr(e)) => {
                    // STATUS=-3 already sent to the caller; log the
                    // inner error so operators have a breadcrumb —
                    // without it, every `ctl invoke` failure is an
                    // opaque numeric code on the client.
                    nolibc_rt::eprintln!("daemon: ubus method error: {e}");
                    continue;
                }
                Ok(ubus::server::DispatchOutcome::Malformed(e)) => {
                    nolibc_rt::eprintln!("daemon: ubus malformed invoke: {e}");
                    continue;
                }
                Err(ubus::error::UbusError::Closed) => {
                    // Broker dropped us. Drop the connection so
                    // subsequent ticks skip the drain cleanly instead
                    // of re-polling a poisoned transport every tick.
                    nolibc_rt::eprintln!(
                        "daemon: ubus broker disconnected; control surface offline"
                    );
                    ubus_conn = None;
                    break;
                }
                Err(e) => {
                    nolibc_rt::eprintln!("daemon: ubus poll error: {e}");
                    ubus_conn = None;
                    break;
                }
            }
        }
        let now = crate::platform::clock_now_unix_ms();
        if now >= next_sweep_ms {
            // Per-modem collector sweep. Each entry's session is shared
            // with `tick`'s URC reactor through `SessionModemBus`; both
            // sides hold the entry's role lock for the duration of
            // their transaction so AT request/response framing stays
            // linear.
            for entry in modems.iter() {
                entry.role.lock().run_collector_sweep(&entry.sweep_cfg);
                // Drain whatever the sweep stashed and ship it to
                // netifd here, AFTER the role lock dropped — keeps
                // ubus IO off the AT-bus / SMS / URC critical path.
                drain_and_publish(entry);
            }
            next_sweep_ms = now.saturating_add(SWEEP_INTERVAL_MS);
        }
        if now >= next_reconcile_ms {
            // Per-modem bringup reconcile. `decide()` is cheap (no
            // AT I/O) for entries that aren't due; only cold-start
            // / dropped-bearer cases do AT work.
            for entry in modems.iter() {
                if !entry.session_cfg.reconcile {
                    continue;
                }
                entry
                    .role
                    .lock()
                    .run_bringup_reconcile(&entry.session_cfg, now);
            }
            next_reconcile_ms = now.saturating_add(RECONCILE_INTERVAL_MS);
        }
        // Tick every modem on every loop iteration. Sequential is
        // correct: each tick locks one role and does AT-side I/O on
        // its own TTY, so there's no contention between modems and
        // the 100 ms `passive_drain` slice runs once per modem per
        // loop iteration. Total tick floor scales `N × 100 ms`. A
        // tick error on one modem doesn't skip the others, but does
        // increment the shared `consecutive_errors` breaker — a
        // wedged-but-shared root cause (e.g. signalfd FD storm)
        // still trips the supervisor restart at the same threshold.
        let mut any_err = false;
        for entry in modems.iter() {
            match entry.role.lock().tick_one_slice(now) {
                Ok(_) => {}
                Err(e) => {
                    any_err = true;
                    consecutive_errors += 1;
                    nolibc_rt::eprintln!(
                        "daemon: tick error on {} ({consecutive_errors}/{MAX_CONSECUTIVE_ERRORS}): {e}",
                        entry.name
                    );
                    // Transport-class errors (TTY closed, mid-write
                    // EIO, dispatch deadline exceeded) are usually a
                    // wedged USB endpoint that procd-respawn would
                    // also have to recover from. Try an in-process
                    // re-open first; if it succeeds, the next tick
                    // resets `consecutive_errors`. Per-modem scope —
                    // a wedged modem0 doesn't reopen modem1.
                    if crate::sms::daemon_role::is_transport_class(&e) {
                        let tty_path = entry.tty.clone();
                        let baud = entry.baud;
                        let factory = || -> Result<_, crate::platform::tty::OpenError> {
                            let t = crate::platform::tty::TtyTransport::open(&tty_path, baud)?;
                            Ok(crate::engine::session::cellctl_session(t))
                        };
                        match entry.role.lock().handle_transport_failure(factory) {
                            Ok(()) => {
                                nolibc_rt::eprintln!(
                                    "daemon: in-process transport reopen succeeded against {} ({})",
                                    entry.tty,
                                    entry.name
                                );
                            }
                            Err(open_err) => {
                                nolibc_rt::eprintln!(
                                    "daemon: transport reopen against {} ({}) failed: {}",
                                    entry.tty,
                                    entry.name,
                                    open_err.message()
                                );
                            }
                        }
                    }
                }
            }
        }
        if !any_err {
            consecutive_errors = 0;
        } else {
            if consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
                nolibc_rt::eprintln!(
                    "daemon: giving up after {MAX_CONSECUTIVE_ERRORS} consecutive errors"
                );
                return 75; // EX_TEMPFAIL — supervisor restart hint.
            }
            // `nolibc_rt::time::sleep` folds signal-induced early
            // wakeup (SIGTERM/SIGINT mid-backoff) into a clean
            // `Ok` so the next iteration's `take_sighup` poll
            // surfaces the signal without a separate match arm here.
            if let Err(e) = nolibc_rt::time::sleep(ERROR_BACKOFF) {
                nolibc_rt::eprintln!("daemon: sleep: {e:?}");
            }
        }
    }

    /// Read `/proc/sys/kernel/hostname` for the metric `host:` tag.
    /// Failure (read error, empty file) collapses to `"router"` —
    /// metrics keep flowing under a generic tag rather than the sweep
    /// dying over an unreadable sysctl.
    fn read_hostname() -> alloc::string::String {
        use alloc::string::ToString;
        let fd = match rustix::fs::open(
            "/proc/sys/kernel/hostname",
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(_) => return "router".to_string(),
        };
        let mut buf = [0u8; 256];
        match rustix::io::read(&fd, &mut buf) {
            Ok(n) if n > 0 => {
                // Trim trailing newline + any whitespace.
                let end = buf[..n]
                    .iter()
                    .position(|&b| b == b'\n' || b == b'\0')
                    .unwrap_or(n);
                match core::str::from_utf8(&buf[..end]) {
                    Ok(s) if !s.is_empty() => s.trim().to_string(),
                    _ => "router".to_string(),
                }
            }
            _ => "router".to_string(),
        }
    }

    fn write_pidfile(path: &str) -> Result<(), rustix::io::Errno> {
        use rustix::fd::AsFd;
        let pid = rustix::process::getpid();
        let s = format!("{}\n", pid.as_raw_nonzero().get());
        let fd = rustix::fs::open(
            path,
            OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )?;
        // `write(2)` may return short / EINTR; a truncated PID file would
        // break daemon detection in `sms wait`.
        crate::platform::io::write_all_fd(fd.as_fd(), s.as_bytes())
    }

    /// `mkdir(path, 0755)` that's idempotent on EEXIST. We only need
    /// one level here — the init script's `mkdir -p $state_dir` covers
    /// the parent, and `JsonlStorage::open` creates `{path}/sms` inside.
    fn ensure_dir_one_level(path: &str) -> Result<(), rustix::io::Errno> {
        match rustix::fs::mkdir(path, Mode::from_bits_truncate(0o755)) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Take whatever IpPlane the sweep stashed and ship it to
    /// netifd, *after* the entry's `role.lock()` has dropped.
    /// Short-circuits on identical-to-last-published planes:
    /// sweeps re-emit the same state every 30 s in steady state,
    /// so without this guard we'd burn ~8k no-op ubus round-trips
    /// per modem per day.
    fn drain_and_publish(entry: &crate::sms::multi_modem::ModemEntry) {
        let plane = entry.pending_plane().lock().take();
        let iface = entry.proto_iface().lock().clone();
        let (Some(plane), Some(iface)) = (plane, iface) else {
            return;
        };
        if entry.last_published.lock().as_ref() == Some(&plane) {
            return;
        }
        if crate::platform::netifd_ubus::publish_and_count(&iface, &plane, "sweep").is_ok() {
            *entry.last_published.lock() = Some(plane);
        }
    }

    /// Look up `cfg.modems[0]`, synthesising one named `default_name`
    /// when the UCI is empty. Used by the single-modem CLI overrides
    /// (`--apn=`, `--netifd-iface=`, `--reconcile`) so an operator
    /// can drive the daemon entirely from CLI flags without writing
    /// to `/etc/config/cellctl`.
    fn ensure_first_modem<'a>(
        cfg: &'a mut crate::collector::uci::CellctlUci,
        default_name: &str,
    ) -> &'a mut crate::collector::uci::ModemUci {
        if cfg.modems.is_empty() {
            cfg.modems.push(crate::collector::uci::ModemUci::with_name(
                default_name.into(),
            ));
        }
        &mut cfg.modems[0]
    }
}

/// Reusable: validate that a parsed config is non-empty/usable. Surfaces
/// "no modems" and "duplicate modem name" early so the daemon doesn't run a
/// silently-no-op loop.
pub fn validate(cfg: &DaemonConfig) -> Result<(), &'static str> {
    if cfg.modems.is_empty() {
        return Err("config has no [[modem]] entries");
    }
    // Daemon validation runs once at config load on a small modem list; an
    // alloc-backed Vec keeps the duplicate check correct for any modem count
    // without a fixed-capacity escape hatch.
    let mut seen: alloc::vec::Vec<&str> = alloc::vec::Vec::with_capacity(cfg.modems.len());
    for m in &cfg.modems {
        if seen.contains(&m.name.as_str()) {
            return Err("duplicate modem name");
        }
        seen.push(m.name.as_str());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collector::config::{
        CollectorSection, DaemonSection, DatadogSink, ModemConfig, ModemLocator, SinkConfig,
    };
    use alloc::string::ToString;
    use alloc::vec;

    fn cfg(modems: alloc::vec::Vec<ModemConfig>) -> DaemonConfig {
        DaemonConfig {
            daemon: DaemonSection::default(),
            sink: SinkConfig {
                datadog: DatadogSink::default(),
            },
            collector: CollectorSection::default(),
            modems,
        }
    }

    #[test]
    fn validate_rejects_empty_modems() {
        assert!(validate(&cfg(vec![])).is_err());
    }

    #[test]
    fn validate_rejects_duplicate_names() {
        let m = |n: &str| ModemConfig {
            name: n.to_string(),
            locator: ModemLocator::UsbPortPath("2-1.2".into()),
            baud: None,
            session: Default::default(),
        };
        let err = validate(&cfg(vec![m("a"), m("a")])).unwrap_err();
        assert!(err.contains("duplicate"));
    }

    #[test]
    fn validate_accepts_unique_names() {
        let m = |n: &str| ModemConfig {
            name: n.to_string(),
            locator: ModemLocator::UsbPortPath("2-1.2".into()),
            baud: None,
            session: Default::default(),
        };
        assert!(validate(&cfg(vec![m("a"), m("b")])).is_ok());
    }
}
