# cellctl-at-codec

Typed, allocation-conscious codecs for AT commands used by cellular modems.
The crate is `no_std` with `alloc` and contains no transport, clock, logging,
or operating-system integration.

The package is published as `cellctl-at-codec`; its Rust library is named
`at_codec`.

```toml
[dependencies]
at-codec = { package = "cellctl-at-codec", version = "0.1" }
```

The crate provides:

- request encoders and response decoders for 3GPP TS 27.007 commands and
  selected vendor extensions;
- command metadata for timeouts, scheduling, quiet windows, and modem-state
  preconditions;
- unsolicited result code (URC) parsing;
- PLMN helpers; and
- GSM 7-bit, UCS-2, UDH, and SMS PDU codecs.

For example, a command can be encoded and its response decoded without an I/O
runtime:

```rust
use at_codec::command::AtCommand;
use at_codec::commands::csq::{Csq, SignalQuality};

let mut request = [0_u8; 16];
let len = Csq.encode(&mut request).expect("request fits");
assert_eq!(&request[..len], b"AT+CSQ");

let quality = Csq::decode(b"\r\n+CSQ: 18,3\r\n").expect("valid response");
assert_eq!(quality, SignalQuality { rssi: 18, ber: 3 });
```

Applications that need framing, deadlines, retry gates, URC dispatch, and
record/replay can pair this crate with
[`cellctl-at-engine`](https://crates.io/crates/cellctl-at-engine).

This is a pre-1.0 crate: public APIs may change between minor releases.

## License

Apache-2.0.
