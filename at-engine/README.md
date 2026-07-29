# cellctl-at-engine

A synchronous, runtime-neutral AT-command session and framing engine for
cellular modems. The crate is `no_std` with `alloc`.

The package is published as `cellctl-at-engine`; its Rust library is named
`at_engine`.

```toml
[dependencies]
at-engine = { package = "cellctl-at-engine", version = "0.1" }
```

`cellctl-at-engine` builds on
[`cellctl-at-codec`](https://crates.io/crates/cellctl-at-codec) and provides:

- a small synchronous `Transport` seam;
- command framing, response classification, and per-command deadlines;
- scheduling gates for modem-state preconditions, quiet windows, and
  disruptive-command re-probes;
- synchronous URC routing, including multi-line SMS notifications;
- injectable clock, telemetry, and error-snapshot traits; and
- transport recording plus an optional `replay` feature.

Platform I/O stays outside the crate. A runtime implements two methods and
passes the transport to a `Session`:

```rust
use at_engine::transport::{Transport, TransportError};

struct ModemPort;

impl Transport for ModemPort {
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, TransportError> {
        // Read bytes from a serial port or another modem channel.
        let _ = buffer;
        Err(TransportError::WouldBlock)
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        // Write the complete AT request.
        let _ = bytes;
        Ok(())
    }
}
```

Production sessions are constructed with explicit clock and telemetry seams;
there is no implicit platform clock. See the
[API documentation](https://docs.rs/cellctl-at-engine) for `Session::with_seams`
and the available no-op telemetry and dump sinks.

This is a pre-1.0 crate: public APIs may change between minor releases.

## License

Apache-2.0.
