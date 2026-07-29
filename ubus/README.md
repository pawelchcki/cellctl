# cellctl-ubus

Pure-Rust, `no_std + alloc` building blocks for speaking the
[OpenWrt ubus](https://openwrt.org/docs/techref/ubus) wire protocol.

The package is published as `cellctl-ubus`; its Rust library is named `ubus`,
so downstream code keeps the natural `ubus::…` import path.

```toml
[dependencies]
ubus = { package = "cellctl-ubus", version = "0.1" }
```

`cellctl-ubus` provides both sides of a connection:

- a synchronous client with `HELLO`, exact object lookup, and method invocation;
- an object provider with registration, dispatch, replies, and removal;
- blob and blobmsg encoding/decoding compatible with the OpenWrt wire format;
- a transport trait that keeps Unix sockets, polling, and platform policy outside
  the protocol crate;
- strict framing and typed errors for malformed, closed, timed-out, and non-zero
  status responses.

The crate intentionally implements a focused protocol subset. It is not a
drop-in replacement for the C `libubus` API.

## Architecture

```mermaid
flowchart LR
    subgraph Process["your no_std process"]
        App["application"]
        Client["UbusClient&lt;T&gt;<br/>lookup · invoke"]
        Object["UbusObject<br/>methods · handlers"]
        Server["UbusConnection&lt;T&gt;<br/>register · dispatch"]
        Codec["wire + envelope<br/>blob + blobmsg"]

        App --> Client
        App --> Object --> Server
        Client --> Codec
        Server --> Codec
    end

    Codec --> Seam{{"Transport"}}
    Seam <--> Socket["platform adapter<br/>Unix socket + poll"]
    Socket <--> Broker[("OpenWrt ubusd<br/>or ubusd-rs")]
    Broker <--> Services["system · network<br/>rpcd · your objects"]

    classDef api fill:#17324d,color:#fff,stroke:#79b8ff,stroke-width:1.5px;
    classDef protocol fill:#243b53,color:#fff,stroke:#9fb3c8;
    classDef seam fill:#fff4cc,color:#5c4500,stroke:#d4a72c,stroke-width:2px;
    classDef external fill:#e8f5e9,color:#17351f,stroke:#57a773;
    class Client,Object,Server api;
    class Codec protocol;
    class Seam seam;
    class Socket,Broker,Services external;
```

The protocol layer never opens a socket. Applications supply a `Transport`
implementation, which makes the same client and object-provider logic usable
with a Linux Unix socket, an embedded runtime, or an in-memory test pair.

## Client

Given a platform transport connected to an ubus broker:

```rust
use ubus::client::UbusClient;
use ubus::{BlobMsgTable, Transport};

fn call_system_board<T: Transport>(transport: T) -> ubus::Result<Vec<u8>> {
    let mut client = UbusClient::connect(transport)?;
    let system = client.lookup("system")?;
    client.invoke(system, "board", &BlobMsgTable::empty())
}
```

Invocation replies are returned as the contents of the reply blobmsg table.
Use `blobmsg::lookup`, `BlobIter`, or the typed `BlobRef` accessors to read
fields:

```rust
use ubus::blobmsg;

fn hostname(reply: &[u8]) -> Option<&str> {
    blobmsg::lookup(reply, "hostname")?.as_str()
}
```

## Object provider

An object is a name plus method handlers. `connect_and_register` performs the
broker handshake and object registration; `poll_one` dispatches at most one
queued frame:

```rust
use ubus::server::UbusConnection;
use ubus::{BlobMsgTable, DispatchOutcome, Transport, UbusObject};

fn serve_once<T: Transport>(transport: T) -> ubus::Result<DispatchOutcome> {
    let object = UbusObject::new("example.echo").method("ping", |_args| {
        Ok(BlobMsgTable::build(|reply| {
            reply.put_str(Some("message"), "pong");
        }))
    });

    let mut connection = UbusConnection::connect_and_register(transport, object)?;
    connection.poll_one()
}
```

Handlers receive the inner contents of the incoming blobmsg table and return a
`BlobMsgTable`. Handler failures are translated into an ubus status and also
surfaced as `DispatchOutcome::HandlerErr`, so applications can record them
without coupling this crate to a logging stack.

## Implementing a transport

`Transport` is deliberately small:

```rust
use ubus::wire::Frame;
use ubus::{Transport, UbusError};

struct MyTransport {
    // socket, poller, or runtime-specific state
}

impl Transport for MyTransport {
    fn send(&mut self, frame: &Frame) -> Result<(), UbusError> {
        // Encode with `ubus::wire::Codec`, then finish every partial write.
        todo!()
    }

    fn recv(&mut self) -> Result<Option<Frame>, UbusError> {
        // Return None when no complete frame is buffered yet.
        todo!()
    }

    fn wait_recv(&mut self) {
        // Park with poll/epoll/yield between non-blocking receive attempts.
    }
}
```

The repository's `cellctl` runtime contains a Linux Unix-socket adapter. It is
kept outside this crate so `cellctl-ubus` stays `no_std`, runtime-neutral, and
straightforward to test.

## The ubus family

The repository groups the protocol and its compatibility machinery together:

```text
ubus/
├── README.md          this document
├── Cargo.toml         cellctl-ubus: the publishable protocol crate
├── src/
├── broker/            ubusd-rs: pure-Rust broker, library + binary
├── testkit/           cross-broker fixtures, goldens, and fault injection
└── libubox-sys/       narrow libubox/libubus FFI used by compatibility tests
```

```mermaid
flowchart TB
    Protocol["cellctl-ubus<br/>public protocol crate"]
    Broker["ubusd-rs<br/>in-tree broker"]
    Testkit["ubus-testkit<br/>matrix + goldens + fault shims"]
    FFI["libubox-sys<br/>reference C implementation seam"]
    Upstream["upstream ubusd / libubus"]

    Broker --> Protocol
    Testkit --> Protocol
    Testkit --> Broker
    Testkit --> FFI --> Upstream
    Testkit -. "canonical wire parity" .-> Upstream

    classDef public fill:#0969da,color:#fff,stroke:#0550ae,stroke-width:2px;
    classDef internal fill:#f6f8fa,color:#24292f,stroke:#8c959f;
    classDef reference fill:#fff8c5,color:#24292f,stroke:#bf8700;
    class Protocol public;
    class Broker,Testkit,FFI internal;
    class Upstream reference;
```

Only the protocol crate is part of the initial public release. The nested
broker, testkit, and FFI crates remain workspace-private while their APIs and
packaging settle.

## Compatibility and scope

The in-tree compatibility suite exercises the same scenarios against
`ubusd-rs` and pinned OpenWrt reference binaries. Canonical wire transcripts
and checked-in goldens catch differences in frame headers, attribute order,
padding, status codes, and broker-minted identifiers.

Current design constraints:

- synchronous, non-blocking-poll-oriented API;
- an allocator is required (`alloc`), but the standard library is not;
- the caller owns connection setup, deadlines, and scheduling;
- focused on the ubus operations exercised by `cellctl`;
- pre-1.0: public APIs may still change between minor releases.

For the full testing doctrine, see
[`docs/ubus-compat-testing.md`](https://github.com/pawelchcki/cellctl/blob/main/docs/ubus-compat-testing.md).

## Development

From the workspace root:

```sh
cargo test -p cellctl-ubus
cargo check -p cellctl-ubus
cargo package -p cellctl-ubus
```

The cross-broker suites require the private support crates and, for live
reference runs, artifacts built under `.dep/bin/`.

## License

Apache-2.0.
