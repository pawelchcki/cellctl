# Crate publication plan

The public surface should be a small set of reusable protocol and state-machine
crates. Runtime binaries, hardware-specific adapters, test infrastructure, and
unstable experiments stay private.

## Selected crates

| Release order | Current path | crates.io package | Rust import | Rationale |
| ---: | --- | --- | --- | --- |
| 1 | `ubus/` | `cellctl-ubus` | `ubus` | Self-contained `no_std + alloc` protocol, client, and object provider |
| 2 | `at-codec/` | `cellctl-at-codec` | `at_codec` | Typed 3GPP AT codecs with no platform dependency |
| 3 | `at-engine/` | `cellctl-at-engine` | `at_engine` | Reusable framing, sessions, retry, URC dispatch, record, and replay |
| 4 | `sms/` | `cellctl-sms` | `sms` | Transport-independent SMS and USSD orchestration |

The prefixed package names make ownership and provenance clear and avoid
collisions with existing generic package names. Library target names remain
short, so users can write `ubus::…`, `at_codec::…`, `at_engine::…`, and
`sms::…`.

`cellctl-ubus` is the first prepared package. The other three names describe
the intended publication boundary; their manifests should be given the same
metadata and package-vs-library naming treatment immediately before release.

## Keep private for now

| Path | Reason |
| --- | --- |
| workspace root (`cellctl`) | Product runtime and deployment binary |
| `ubus/broker/` | Broker behavior is useful publicly, but its operational API and compatibility promise need a separate release decision |
| `ubus/testkit/` | Repository-specific dev infrastructure and artifact dependencies |
| `ubus/libubox-sys/` | Narrow, dev-only FFI tied to the compatibility harness |
| `nolibc-rt/` | Opinionated freestanding runtime coupled to this workspace's binaries |
| `mediatek/` | Hardware-specific experimental tooling |
| `experimental/` | Explicitly unstable carrier integrations |

If the broker matures into a supported standalone project, reserve
`cellctl-ubusd` for it and publish it independently from the protocol crate.

## Dependency and release order

```mermaid
flowchart LR
    Codec["cellctl-at-codec"]
    Engine["cellctl-at-engine"]
    SMS["cellctl-sms"]
    Ubus["cellctl-ubus"]

    Codec --> Engine
    Codec --> SMS
    Ubus

    classDef first fill:#0969da,color:#fff,stroke:#0550ae,stroke-width:2px;
    classDef later fill:#f6f8fa,color:#24292f,stroke:#8c959f;
    class Ubus first;
    class Codec,Engine,SMS later;
```

`cellctl-ubus` has no path dependency and can ship independently. For the AT
family, publish `cellctl-at-codec` first, then publish the engine and SMS crates
with both a crates.io version and a local `path` in their dependency entries.
That keeps repository builds local while producing valid crates.io packages.

## Release gate

Before publishing each crate:

1. Confirm its package name with `cargo search`; search results do not constitute
   a reservation.
2. Add repository, documentation, readme, keywords, categories, and an explicit
   package `include` list.
3. Keep the short Rust crate name with an explicit `[lib] name`.
4. Replace internal-only dependencies or add compatible crates.io `version`
   requirements alongside local `path` requirements.
5. Run `cargo fmt`, the crate's tests and lints, `cargo package`, and
   `cargo publish --dry-run`.
6. Inspect the generated package contents and its clean-room build.
7. Tag and publish dependencies before dependants.

Publication should happen from the public `cellctl` sibling repository, after
the selected tree has been reviewed for internal fixtures, credentials,
generated artifacts, and staging-only documentation.
