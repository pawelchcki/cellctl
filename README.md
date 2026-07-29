# cellctl

Cellular modem control for OpenWrt, written in Rust.

`cellctl` discovers and controls cellular modems, brings up data sessions,
handles SMS and USSD, and exposes the result through a CLI, an OpenWrt `ubus`
service, and LuCI. Its first-class target is the Fibocom FM350-GL
(MediaTek T700), while the AT protocol layers use standard 3GPP vocabulary and
keep vendor-specific behavior isolated.

> [!IMPORTANT]
> `cellctl` is pre-1.0 software under active development. The FM350-GL is the
> only modem in the built-in hardware catalog today. Treat the CLI and
> configuration formats as evolving interfaces.

## Why cellctl?

- **One control plane:** modem discovery, AT commands, data-session bring-up,
  SMS, USSD, telemetry, and OpenWrt integration live in one workspace.
- **Built for routers:** production binaries are `no_std`, use a small explicit
  Linux syscall surface, and can be built statically for
  `aarch64-unknown-linux-none`.
- **Script-friendly:** command results use JSON or NDJSON rather than
  presentation-oriented terminal output.
- **OpenWrt-native:** the daemon registers a `cellctl` object with `ubus`;
  packages include a procd service, a netifd protocol handler, rpcd ACLs, and
  LuCI views.
- **Protocol fidelity:** an in-tree Rust `ubusd` implementation and compatibility
  testkit compare behavior with upstream `ubusd`, `libubus`, `rpcd`, and `uci`.
- **Record and replay:** capture raw modem traffic, slice it into exchanges, and
  redact sensitive fields before turning a real session into a test fixture.

## What works today

| Area | Current surface |
| --- | --- |
| Discovery | Detect FM350-GL devices by USB VID/PID and persist friendly aliases |
| AT | Run typed AT commands against an explicit TTY, an alias, or an autodetected modem |
| Data | Reconcile an FM350 from fresh enumeration to an active PDN connection / PDU session |
| Messaging | List, read, send, sync, wait for, and delete SMS; send USSD short codes |
| Daemon | Multi-modem state, SMS storage, serving-cell status, and a `ubus` control object |
| OpenWrt | procd, UCI, netifd, standalone `.ipk` builds, and LuCI pages |
| Diagnostics | Raw capture plus cut, grep, replay, and field-aware redaction |
| Compatibility | Cross-implementation suites for the ubus wire protocol and adjacent OpenWrt tools |
| MediaTek | Experimental, read-only BootROM inspection in the separate `mediatek` binary |

## Quick start

The repository pins the required Rust nightly and components in
`rust-toolchain.toml`.

```sh
git clone https://github.com/pawelchcki/cellctl.git
cd cellctl

cargo build --locked -p cellctl
target/debug/cellctl --help
```

On a Linux host with an FM350 attached:

```sh
# Show supported models and detect connected hardware.
target/debug/cellctl modems list
sudo target/debug/cellctl modems detect

# Let cellctl autodetect the modem and query signal quality.
sudo target/debug/cellctl at +CSQ

# Or address a known TTY directly.
sudo target/debug/cellctl at --tty=/dev/ttyUSB2 +CEREG
```

Persist a stable alias based on the physical USB topology, then reuse it across
commands:

```sh
sudo target/debug/cellctl modems add modem0 --usb-port 2-1.1
sudo target/debug/cellctl at --modem modem0 +CSQ
sudo target/debug/cellctl bringup --modem modem0 --apn internet
```

USB topology paths such as `2-1.1` survive TTY renumbering and are preferable
to hard-coded `/dev/ttyUSB*` paths.

## CLI tour

```text
cellctl modems ...    list, detect, add, or remove modem aliases
cellctl at ...        run a typed AT command
cellctl bringup ...   establish a cellular data session
cellctl sms ...       list, read, send, sync, wait for, or delete SMS
cellctl ussd ...      send a USSD short code
cellctl capture ...   record raw modem TX/RX
cellctl dump ...      cut, grep, or redact a recording
cellctl daemon ...    run the multi-modem OpenWrt service
cellctl ctl ...       call the daemon through ubus
```

Typical invocations:

```sh
cellctl bringup --usb-port 2-1.1 --apn internet --pdp-type IPV4V6
cellctl sms send --modem modem0 --to=+48123123123 --body="hello"
cellctl ussd send '*101#'
cellctl ctl status_serving_cell --modem=modem0
```

Capture and sanitize a real AT exchange:

```sh
cellctl capture --tty=/dev/ttyUSB2 --duration=5 \
  --out=session.dump -- ATE0 AT+CSQ AT+CEREG?

cellctl dump cut --on=ok-error-boundary session.dump
cellctl dump redact --field=all session.dump > session.redacted.dump
```

AT and bring-up commands emit machine-readable records. `cellctl ctl` accepts a
JSON object for method arguments and renders the `ubus` reply as JSON:

```sh
cellctl ctl sms_send \
  '{"modem":"modem0","to":"+48123123123","body":"hello"}'
```

## OpenWrt

The freestanding production build targets 64-bit ARM:

```sh
cargo build-cellctl
```

The resulting binary is:

```text
target/aarch64-unknown-linux-none/release/cellctl
```

The standalone package builder currently targets OpenWrt 24.10 on
`aarch64_cortex-a53` and requires GNU tar:

```sh
cargo build-cellctl
./packaging/ipk/build.sh
```

It produces two packages under `packaging/ipk/out/`:

- `cellctl`: binary, procd service, UCI defaults, and netifd protocol handler
- `luci-app-cellctl`: LuCI views, menu entry, and rpcd ACL

Copy both packages to the router and install them with `opkg`. Configure the
modem using its physical USB port and the carrier APN:

```sh
uci set cellctl.modem0.device='2-1.1'
uci set cellctl.modem0.apn='internet'
uci set cellctl.modem0.reconcile='1'
uci commit cellctl

/etc/init.d/cellctl enable
/etc/init.d/cellctl restart
```

The LuCI application appears under **Network → Cellular**. To expose the data
session as a normal OpenWrt network interface:

```sh
uci set network.mobile0='interface'
uci set network.mobile0.proto='cellctl'
uci set network.mobile0.modem='modem0'
uci commit network
ifup mobile0
```

See [`packaging/openwrt/files/etc/config/cellctl`](packaging/openwrt/files/etc/config/cellctl)
for the complete annotated configuration.

## Architecture

```mermaid
flowchart TD
    CLI["cellctl CLI"] --> Daemon["cellctl runtime"]
    LuCI["LuCI"] --> Broker["OpenWrt ubusd"]
    Ctl["cellctl ctl"] --> Broker
    Broker --> Daemon

    Daemon --> Bringup["data-session reconciler"]
    Daemon --> SMS["SMS / USSD"]
    Daemon --> Observe["observability"]

    Bringup --> Engine["at-engine"]
    SMS --> Engine
    Engine --> Codec["at-codec"]
    Engine --> TTY["TTY / USB topology"]
```

The production crates are `no_std + alloc`. Platform behavior—TTY access,
signals, sockets, time, and filesystem operations—sits behind narrow Linux
adapters so protocol and state-machine code remains deterministic under test.

### Workspace map

| Path | Purpose |
| --- | --- |
| `src/` | Main library, CLI, daemon, collectors, platform adapters, and telemetry |
| `at-codec/` | AT command encoding, response parsing, URCs, PLMN, and SMS PDU codecs |
| `at-engine/` | Framing, sessions, retries, URC dispatch, recording, and replay |
| `sms/` | Transport-independent SMS and USSD orchestration |
| `ubus/` | `no_std` ubus client and object-provider protocol |
| `ubusd-rs/` | Pure-Rust reimplementation of the OpenWrt broker |
| `ubus-testkit/` | Cross-broker fixtures, matrix runners, goldens, and fault injection |
| `libubox-sys/` | Focused FFI used for real `libubus` compatibility roles |
| `nolibc-rt/` | Allocator, startup, stdio, process, networking, and time for freestanding binaries |
| `mediatek/` | Experimental read-only MediaTek BootROM tooling |
| `packaging/` | OpenWrt, LuCI, procd, systemd, and standalone IPK assets |
| `experimental/` | Unstable operator self-care integrations; excluded from the default feature set |

## Development

Run the main workspace checks:

```sh
cargo fmt --all -- --check
tools/cargo.sh clippy --workspace \
  --no-default-features --features testing --lib --tests -- -D warnings
tools/cargo.sh test --workspace \
  --no-default-features --features testing --lib --tests
```

Install the complete pre-commit suite with
[uv](https://docs.astral.sh/uv/):

```sh
uv sync
uv run pre-commit install
uv run pre-commit run --all-files
```

The ubus compatibility suites can run against the in-tree broker or real
OpenWrt reference binaries. See
[`docs/ubus-compat-testing.md`](docs/ubus-compat-testing.md) for the matrix,
builder, fault profiles, and golden-update workflow.

Build the separate freestanding MediaTek utility with:

```sh
cargo build-mediatek
```

## Safety and privacy

Modem control is not a read-only activity. Data-session, SMS, and USSD
operations can change device state or incur carrier charges. Review commands
before running them against a production SIM.

Traffic captures can contain IMSIs, MSISDNs, APNs, serving-cell identifiers,
credentials, and message bodies. Before sharing a fixture, run:

```sh
cellctl dump redact --field=all capture.dump > capture.redacted.dump
```

Everything under [`experimental/`](experimental/) has no stability promise.
The carrier self-care integrations use undocumented endpoints and may handle
long-lived account credentials; they are disabled by default.

## License

Licensed under the [Apache License 2.0](LICENSE).
